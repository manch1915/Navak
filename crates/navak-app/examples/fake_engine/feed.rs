//! The session feed of the stand-in engine (protocol 1.5): made-up
//! transcripts read in pages, whole tool outputs, and a live stream of turns
//! into the session whose newest page was read last.
//!
//! A transcript is `turns` turns of fifteen items that give ten rows each:
//! what the user sent, reasoning, an answer in markdown with a code block,
//! five tool calls with their results (some failed, some cut like the
//! engine cuts long output), a closing answer and the end of the turn.
//! Streamed items are added to the transcript as the agent writes them, so
//! a reload finds them.

use std::collections::HashMap;

use super::{code, media};
use std::sync::{Mutex, PoisonError};

use navak_core::event::{
    AgentEvent, ContentBlock, FeedItem, TokenUsage, Truncation, TurnOutcome, TurnSummary,
};
use navak_core::model::SessionId;
use navak_ipc::{EventBus, RpcError, ToolOutput, TranscriptPage};
use serde_json::json;

/// Rows a turn gives in the feed.
pub(crate) const ROWS_PER_TURN: usize = 10;

const ANSWERS: [&str; 4] = [
    "### Что сделано\n\n- Карточка инструмента — отдельный элемент ленты, блок кода больше не рвётся.\n- Высоту раскрытой карточки сообщаем списку через `remeasure_items`.\n\n```rust\npub struct ToolCard {\n    summary: SharedString,\n    output: Option<Truncated<40>>,\n}\n```",
    "Готово: **12** тестов прошли, предупреждений нет. Дальше — обрезка вывода и *клавиатура*.",
    "The retry loop now waits with full jitter between 100 ms and 5 s, and a connection that lived longer than a minute resets the pause.\n\n1. Read the summary page.\n2. Apply the diff.\n3. Keep the anchor.",
    "Проверил на 10 000 элементах: прокрутка ровная, память держится. Осталось замерить поток у низа и подгрузку истории.",
];

const COMMANDS: [&str; 3] = [
    "cargo test -p navak-app feed",
    "cargo clippy --workspace --all-targets -- -D warnings",
    "just check",
];

struct Session {
    items: Vec<FeedItem>,
    /// Whole outputs of cut results, by call id.
    full: HashMap<String, String>,
}

/// Transcripts by session, made on first read.
pub(crate) struct Feeds {
    mask_answer: Option<String>,
    turns: usize,
    /// Code-rich turns (`--feed-code 1`).
    code: bool,
    /// Turns with diffs and pictures (`--feed-media 1`).
    media: bool,
    /// Tasks of the list at the end of every transcript (`--tasks N`).
    tasks: usize,
    sessions: Mutex<HashMap<SessionId, Session>>,
    /// The sessions opened last, newest first: the stream goes to the
    /// newest, or to several (`--stream-targets N`).
    recent: Mutex<Vec<SessionId>>,
}

fn item(event: AgentEvent) -> FeedItem {
    FeedItem {
        at: Some(1_764_700_000_000),
        seq: None,
        event,
    }
}

fn long_output(n: usize) -> String {
    (0..n)
        .map(|line| format!("test feed::case_{line:04} ... ok\n"))
        .collect()
}

fn turn(n: usize, turns: usize, rich: bool, pictures: bool, session: &mut Session) {
    let prefix = format!("{n:05}");
    let items = &mut session.items;
    items.push(item(AgentEvent::UserMessage {
        id: Some(format!("u{prefix}")),
        text: format!("Шаг {n}: проверь обрезку тестами, а ревью отдай субагенту."),
        truncated: None,
        images: if pictures {
            media::user_images(n)
        } else {
            Vec::new()
        },
    }));
    items.push(item(AgentEvent::AssistantMessage {
        blocks: vec![ContentBlock::Thinking {
            text: "Сначала прочитаю файл ленты, потом запущу тесты.".to_owned(),
        }],
        parent_tool_use_id: None,
        id: Some(format!("k{prefix}")),
        usage: None,
    }));
    items.push(item(AgentEvent::AssistantMessage {
        blocks: vec![ContentBlock::Text {
            text: if rich {
                code::answer(n, 0, n == turns / 2)
            } else {
                ANSWERS[n % ANSWERS.len()].to_owned()
            },
        }],
        parent_tool_use_id: None,
        id: Some(format!("a{prefix}")),
        usage: None,
    }));
    for call in 0..5 {
        let tool = format!("t{prefix}-{call}");
        let (name, input, output, failed) = if pictures && call == 1 {
            let (name, input, output) = media::edit(n, n == turns / 2);
            (name, input, output, false)
        } else if rich {
            code::tool(n, call)
        } else {
            let (name, input, output) = plain_tool(n, call);
            (name, input, output, call == 2 && n % 11 == 5)
        };
        items.push(item(AgentEvent::AssistantMessage {
            blocks: vec![ContentBlock::ToolUse {
                tool_kind: None,
                canonical: None,
                id: tool.clone(),
                name: name.to_owned(),
                input,
            }],
            parent_tool_use_id: None,
            id: Some(format!("c{prefix}-{call}")),
            usage: None,
        }));
        // Long output is cut like the engine cuts it: 12 KiB + 4 KiB.
        let (content, truncated) = if output.len() > 16 * 1024 {
            let head = &output[..12 * 1024];
            let tail = &output[output.len() - 4 * 1024..];
            session.full.insert(tool.clone(), output.clone());
            (
                format!("{head}{tail}"),
                Some(Truncation {
                    total_bytes: output.len() as u64,
                    head_bytes: 12 * 1024,
                }),
            )
        } else {
            (output, None)
        };
        items.push(item(AgentEvent::ToolResult {
            tool_kind: None,
            tool_use_id: tool,
            content,
            is_error: failed,
            parent_tool_use_id: None,
            id: Some(format!("r{prefix}-{call}")),
            truncated,
            images: if pictures && call == 4 {
                media::tool_images(n)
            } else {
                Vec::new()
            },
            tasks: None,
        }));
    }
    items.push(item(AgentEvent::AssistantMessage {
        blocks: vec![ContentBlock::Text {
            text: if rich {
                code::answer(n, 1, false)
            } else {
                ANSWERS[(n + 1) % ANSWERS.len()].to_owned()
            },
        }],
        parent_tool_use_id: None,
        id: Some(format!("b{prefix}")),
        // What the context held at the turn's last request: it grows
        // turn by turn, as a real session's does.
        usage: Some(TokenUsage {
            input_tokens: 1_200,
            output_tokens: 900,
            cache_read_input_tokens: 30_000 + 2_600 * n as u64,
            cache_creation_input_tokens: 800,
        }),
    }));
    items.push(item(AgentEvent::TurnCompleted(summary(Some(format!(
        "e{prefix}"
    ))))));
}

/// Call `call` of turn `n` of the plain transcript.
fn plain_tool(n: usize, call: usize) -> (&'static str, serde_json::Value, String) {
    match call {
        0 => (
            "Read",
            json!({ "file_path": "C:\\work\\navak\\crates\\navak-app\\src\\feed\\mod.rs" }),
            (1..=40)
                .map(|l| format!("{l}\tline {l}\n"))
                .collect::<String>(),
        ),
        1 => (
            "Edit",
            json!({
                "file_path": "crates/navak-app/src/feed/tool_card.rs",
                "old_string": "h_flex().gap_2().child(self.name.clone())\n",
                "new_string": "h_flex().gap_2().child(self.summary.clone())\n.child(self.time())\n",
            }),
            "The file was updated.".to_owned(),
        ),
        2 => (
            "Bash",
            json!({ "command": COMMANDS[n % COMMANDS.len()], "description": "Run the feed tests" }),
            long_output(if n.is_multiple_of(7) { 900 } else { 6 }),
        ),
        3 => (
            "Grep",
            json!({ "pattern": "remeasure_items" }),
            "Found 3 files\na.rs\nb.rs\nc.rs".to_owned(),
        ),
        _ => (
            "Task",
            json!({ "description": "Ревью диффа", "prompt": "…" }),
            "Два замечания: нет теста на ровно 40 строк.".to_owned(),
        ),
    }
}

fn summary(id: Option<String>) -> TurnSummary {
    TurnSummary {
        outcome: TurnOutcome::Completed,
        result: None,
        terminal_reason: None,
        duration_ms: 8_400,
        total_cost_usd: None,
        session_id: Some("fake".to_owned()),
        turn_id: None,
        usage: Some(TokenUsage {
            input_tokens: 1_200,
            output_tokens: 3_400,
            cache_read_input_tokens: 7_700,
            cache_creation_input_tokens: 0,
        }),
        duration_api_ms: None,
        num_turns: Some(6),
        id,
    }
}

impl Feeds {
    /// Transcripts of `rows` rows (about), per session.
    pub(crate) fn new(rows: usize, code: bool, media: bool) -> Self {
        Self {
            turns: rows.div_ceil(ROWS_PER_TURN),
            mask_answer: None,
            code,
            media,
            tasks: 0,
            sessions: Mutex::new(HashMap::new()),
            recent: Mutex::new(Vec::new()),
        }
    }

    /// Ends every transcript with a list of `tasks` tasks in progress.
    pub(crate) fn with_tasks(mut self, tasks: usize) -> Self {
        self.tasks = tasks;
        self
    }

    pub(crate) fn with_mask_answer(mut self, answer: Option<String>) -> Self {
        self.mask_answer = answer;
        self
    }

    fn with<T>(&self, id: &SessionId, f: impl FnOnce(&mut Session) -> T) -> T {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let session = sessions.entry(id.clone()).or_insert_with(|| {
            let mut session = Session {
                items: Vec::new(),
                full: HashMap::new(),
            };
            if let Some(text) = &self.mask_answer {
                session.items.push(item(AgentEvent::AssistantMessage {
                    blocks: vec![ContentBlock::Text { text: text.clone() }],
                    parent_tool_use_id: None,
                    id: Some("mask-frame".into()),
                    usage: None,
                }));
                return session;
            }
            for n in 0..self.turns {
                turn(n, self.turns, self.code, self.media, &mut session);
            }
            if self.tasks > 0 {
                session.items.extend(
                    super::tasks::transcript_turn(self.tasks)
                        .into_iter()
                        .map(item),
                );
            }
            session
        });
        f(session)
    }

    /// `sessions.transcript`: the page before `before` (`b<index>`), or the
    /// newest one joined with what the bus still holds.
    pub(crate) fn page(
        &self,
        bus: &EventBus,
        id: &SessionId,
        before: Option<&str>,
        limit: u32,
    ) -> Result<TranscriptPage, RpcError> {
        let limit = limit.clamp(1, 1000) as usize;
        let read = |end: usize| {
            self.with(id, |session| {
                let end = end.min(session.items.len());
                let start = end.saturating_sub(limit);
                let cursor = (start > 0).then(|| format!("b{start}"));
                (session.items[start..end].to_vec(), cursor)
            })
        };
        match before {
            Some(cursor) => {
                let end = cursor
                    .strip_prefix('b')
                    .and_then(|n| n.parse::<usize>().ok())
                    .ok_or_else(|| RpcError::new(navak_ipc::ErrorCode::Conflict, "bad cursor"))?;
                let (items, next_cursor) = read(end);
                Ok(TranscriptPage {
                    items,
                    next_cursor,
                    live: None,
                })
            }
            None => {
                let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
                recent.retain(|kept| kept != id);
                recent.insert(0, id.clone());
                recent.truncate(4);
                navak_ipc::feed::newest_page(bus, id, || Ok(read(usize::MAX)))
            }
        }
    }

    /// `sessions.tool_output`.
    pub(crate) fn tool_output(
        &self,
        id: &SessionId,
        tool_use_id: &str,
    ) -> Result<ToolOutput, RpcError> {
        self.with(id, |session| {
            let result = session.items.iter().find_map(|item| match &item.event {
                AgentEvent::ToolResult {
                    tool_use_id: tool,
                    content,
                    is_error,
                    ..
                } if tool == tool_use_id => Some((content.clone(), *is_error)),
                _ => None,
            });
            match result {
                Some((content, is_error)) => Ok(ToolOutput {
                    tool_use_id: tool_use_id.to_owned(),
                    content: session.full.get(tool_use_id).cloned().unwrap_or(content),
                    is_error,
                    truncated: None,
                }),
                None => Err(RpcError::new(
                    navak_ipc::ErrorCode::NotFound,
                    "no such call",
                )),
            }
        })
    }

    /// The `n` sessions opened last, newest first.
    pub(crate) fn targets(&self, n: usize) -> Vec<SessionId> {
        let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.iter().take(n).cloned().collect()
    }

    /// Records a finished item the stream sent, as the agent writes it.
    pub(crate) fn record(&self, id: &SessionId, event: &AgentEvent) {
        if event.is_feed_item() {
            self.with(id, |session| session.items.push(item(event.clone())));
        }
    }
}

/// An endless stream of turns, one event per call: text pieces of a few
/// characters, then the finished answer, a tool call and its result, the
/// end of the turn.
pub(crate) struct Stream {
    turn: usize,
    step: usize,
}

/// Text pieces per streamed answer.
const PIECES: usize = 120;

impl Stream {
    /// The stream from its first turn.
    pub(crate) fn new() -> Self {
        Self { turn: 0, step: 0 }
    }

    /// The next event.
    pub(crate) fn next_event(&mut self) -> AgentEvent {
        let prefix = format!("s{:05}", self.turn);
        let answer = format!(
            "Поток {}: {}",
            self.turn,
            "длинный ответ приходит кусками по несколько символов, а лента перерисовывает его не чаще кадра. ".repeat(4)
        );
        let pieces: Vec<String> = answer
            .chars()
            .collect::<Vec<_>>()
            .chunks(answer.chars().count().div_ceil(PIECES))
            .map(|chunk| chunk.iter().collect())
            .collect();
        let step = self.step;
        self.step += 1;
        let tool = format!("{prefix}-t");
        match step {
            0 => AgentEvent::UserMessage {
                id: Some(format!("{prefix}-u")),
                text: format!("Потоковый шаг {}", self.turn),
                truncated: None,
                images: Vec::new(),
            },
            n if n <= pieces.len() => AgentEvent::TextDelta {
                text: pieces[n - 1].clone(),
                parent_tool_use_id: None,
            },
            n if n == pieces.len() + 1 => AgentEvent::AssistantMessage {
                blocks: vec![ContentBlock::Text { text: answer }],
                parent_tool_use_id: None,
                id: Some(format!("{prefix}-a")),
                usage: None,
            },
            n if n == pieces.len() + 2 => AgentEvent::ToolCallStarted {
                tool_kind: None,
                canonical: None,
                id: tool,
                name: "Bash".to_owned(),
                parent_tool_use_id: None,
            },
            n if n == pieces.len() + 3 => AgentEvent::AssistantMessage {
                blocks: vec![ContentBlock::ToolUse {
                    tool_kind: None,
                    canonical: None,
                    id: tool,
                    name: "Bash".to_owned(),
                    input: json!({ "command": "cargo test -p navak-app", "description": "Run the tests" }),
                }],
                parent_tool_use_id: None,
                id: Some(format!("{prefix}-c")),
                usage: None,
            },
            n if n == pieces.len() + 4 => AgentEvent::ToolResult {
                tool_kind: None,
                tool_use_id: tool,
                content: long_output(4),
                is_error: false,
                parent_tool_use_id: None,
                id: Some(format!("{prefix}-r")),
                truncated: None,
                images: Vec::new(),
                tasks: None,
            },
            _ => {
                self.turn += 1;
                self.step = 0;
                AgentEvent::TurnCompleted(summary(Some(format!("{prefix}-e"))))
            }
        }
    }
}

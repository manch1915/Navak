//! Requests of a made-up agent (`--requests 1`), for the check of the
//! request cards (`scripts/requests-check.ps1`).
//!
//! Two sessions take part: the newest waiting one becomes «Запросы:
//! разрешения», the next «Запросы: вопрос». The first opens with two
//! permission requests (a shell command whose rule the agent offers to
//! remember, and a file edit), the second with a question that wants the
//! user's own text. Each answer moves the script on, the way an agent would:
//!
//! 1. `perm-bash` answered: nothing new (the edit is next in line);
//! 2. `perm-edit` answered: a question with a single and a multiple choice
//!    opens 300 ms later (`ask-db`);
//! 3. `ask-db` answered: `perm-curl` opens and the agent withdraws it 2 s
//!    later (`cancelled_by_agent`); 1.5 s after that `perm-fetch` opens;
//! 4. `perm-fetch` answered: the session is done.
//!
//! `ask-branch` in the second session is answered on its own.
//!
//! With `--big-input 1` the first session runs another script: `perm-write`
//! is a file write of about 200 KiB announced without its input (`null`, its
//! size only, as the engine does past 64 KiB), which `requests.input` hands
//! out whole after a pause, so the card is seen loading; once it is
//! answered, `perm-huge` opens, an input over 1 MiB that `requests.input`
//! refuses with `too_large`. Every read prints an `INPUT` line: the request
//! and the size handed out, or why it was refused. Every answer
//! is printed as an `ANSWER` line: decision, suggestion, sizes and whether
//! the answer is the one the check expects, never the text itself. An answer
//! to a closed or unknown request is refused with `conflict` and printed as
//! `ANSWER refused`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use navak_core::model::{Attention, AttentionReason, SessionId, SessionState, SessionSummary};
use navak_core::request::{
    PendingRequest, QuestionAnswer, RequestAnswer, RequestClosed, RequestId, RequestKind,
};
use navak_ipc::{ErrorCode, Event, EventBus, Reply, RpcError};
use serde_json::json;

/// Title of the session with the permission requests.
pub(crate) const PERMISSIONS_TITLE: &str = "Запросы: разрешения";
/// Title of the session with the question.
pub(crate) const QUESTION_TITLE: &str = "Запросы: вопрос";

/// How long `requests.input` takes, so the card is seen loading.
const INPUT_PAUSE: Duration = Duration::from_millis(1200);

/// Lines of the big file write.
const BIG_LINES: usize = 4_000;

/// The input of `perm-write`: about 200 KiB of file content.
fn big_write() -> serde_json::Value {
    let content: Vec<String> = (0..BIG_LINES)
        .map(|n| format!("строка {n:05}: the stand-in agent writes a long file in one call"))
        .collect();
    json!({"file_path": r"C:\Projects\navak\target\big-output.txt", "content": content.join("\n")})
}

/// A permission announced without its input, `bytes` long, as the engine
/// sends one past 64 KiB.
fn left_out(
    id: &str,
    session: &SessionId,
    tool: &str,
    description: &str,
    bytes: u64,
) -> PendingRequest {
    let mut request = permission(
        id,
        session,
        tool,
        description,
        serde_json::Value::Null,
        Vec::new(),
    );
    request.input_bytes = bytes;
    request
}

/// The reason the check writes when it refuses the edit.
const DENY_TEXT: &str = "Не трогай этот файл, сделай копию";

/// What the check answers to the questions.
fn expected_answers(id: &str) -> Option<BTreeMap<String, QuestionAnswer>> {
    let mut answers = BTreeMap::new();
    match id {
        "ask-db" => {
            answers.insert(
                "Какую базу берём?".to_owned(),
                QuestionAnswer::One("SQLite".to_owned()),
            );
            answers.insert(
                "Что проверить перед слиянием?".to_owned(),
                QuestionAnswer::Many(vec!["Тесты".to_owned(), "Линтер".to_owned()]),
            );
        }
        "ask-branch" => {
            answers.insert(
                "Как назвать ветку?".to_owned(),
                QuestionAnswer::One("feat/запросы-окна".to_owned()),
            );
        }
        _ => return None,
    }
    Some(answers)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn permission(
    id: &str,
    session: &SessionId,
    tool: &str,
    description: &str,
    input: serde_json::Value,
    suggestions: Vec<serde_json::Value>,
) -> PendingRequest {
    let input_bytes = input.to_string().len() as u64;
    PendingRequest {
        id: RequestId(id.to_owned()),
        session_id: session.clone(),
        kind: RequestKind::Permission,
        tool_name: tool.to_owned(),
        display_name: Some(tool.to_owned()),
        description: Some(description.to_owned()),
        tool_use_id: Some(format!("toolu_{id}")),
        input,
        input_bytes,
        suggestions: suggestions
            .into_iter()
            .map(navak_core::request::Suggestion::raw)
            .collect(),
        allowed_decisions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        opened_at: now_ms(),
    }
}

fn question(id: &str, session: &SessionId, questions: serde_json::Value) -> PendingRequest {
    let input = json!({ "questions": questions });
    let input_bytes = input.to_string().len() as u64;
    PendingRequest {
        id: RequestId(id.to_owned()),
        session_id: session.clone(),
        kind: RequestKind::Question,
        tool_name: "AskUserQuestion".to_owned(),
        display_name: Some("AskUserQuestion".to_owned()),
        description: None,
        tool_use_id: Some(format!("toolu_{id}")),
        input,
        input_bytes,
        suggestions: Vec::new(),
        allowed_decisions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        opened_at: now_ms(),
    }
}

/// The two sessions and every request of the script, by id.
struct Script {
    permissions: SessionId,
    question: SessionId,
    open: Vec<PendingRequest>,
    /// Whole inputs of requests announced without them, by request id.
    full: BTreeMap<String, serde_json::Value>,
    answered: u32,
}

/// The made-up agent's requests; cheap to clone.
#[derive(Clone)]
pub(crate) struct Requests {
    script: Arc<Mutex<Option<Script>>>,
    bus: EventBus,
}

/// The engine's rows, which the requests' attention changes.
pub(crate) type Rows = Arc<Mutex<crate::Data>>;

impl Requests {
    /// No requests until [`Requests::start`].
    pub(crate) fn new(bus: EventBus) -> Self {
        Self {
            script: Arc::new(Mutex::new(None)),
            bus,
        }
    }

    /// Names the two sessions and opens the first requests: the big-input
    /// script when `big`. `summaries` must hold two waiting sessions first.
    pub(crate) fn start(&self, summaries: &mut [SessionSummary], big: bool) {
        let [first, second, ..] = summaries else {
            return;
        };
        first.title = PERMISSIONS_TITLE.to_owned();
        second.title = QUESTION_TITLE.to_owned();
        let at = now_ms();
        for (summary, reason) in [
            (&mut *first, AttentionReason::Permission),
            (&mut *second, AttentionReason::Question),
        ] {
            summary.state = SessionState::Active;
            summary.attention = Some(Attention { reason, since: at });
            summary.preview = None;
        }
        let permissions = first.id.clone();
        let question_session = second.id.clone();
        let mut full = BTreeMap::new();
        let first_requests = if big {
            let input = big_write();
            let bytes = input.to_string().len() as u64;
            full.insert("perm-write".to_owned(), input);
            vec![left_out(
                "perm-write",
                &permissions,
                "Write",
                "Write the generated file",
                bytes,
            )]
        } else {
            Vec::new()
        };
        let mut open = vec![
            permission(
                "perm-bash",
                &permissions,
                "Bash",
                "Run the tests and clean the build folder",
                json!({"command": "npm test -- --watch=false && rm -rf build/ && echo \"готово: сборка очищена, теперь можно собирать заново с нуля без старых артефактов\"", "description": "Run the tests and clean the build folder"}),
                vec![
                    json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"behavior":"allow","destination":"localSettings"}),
                    json!({"type":"addDirectories","directories":["C:\\Projects\\navak\\build"],"destination":"session"}),
                    json!({"type":"setMode","mode":"acceptEdits","destination":"session"}),
                ],
            ),
            permission(
                "perm-edit",
                &permissions,
                "Edit",
                "config.toml",
                json!({"file_path": "C:\\Projects\\navak\\crates\\navak-app\\very\\long\\folder\\name\\that\\keeps\\going\\config.toml", "old_string": "timeout = 30\nretries = 3", "new_string": "timeout = 60\nretries = 3\n# больше времени на медленной сети"}),
                vec![json!({"type":"setMode","mode":"acceptEdits","destination":"session"})],
            ),
            question(
                "ask-branch",
                &question_session,
                json!([{"question": "Как назвать ветку?", "header": "Ветка", "multiSelect": false,
                        "options": [{"label": "feat/requests", "description": "как в плане"},
                                    {"label": "fix/requests"}]}]),
            ),
        ];
        if big {
            // Only the question of the other session stays from the first
            // script.
            open.retain(|r| r.session_id != permissions);
            open.splice(0..0, first_requests);
        }
        *self.lock() = Some(Script {
            permissions,
            question: question_session,
            open,
            full,
            answered: 0,
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Script>> {
        self.script.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `requests.list`.
    pub(crate) fn list(&self, session: Option<&SessionId>) -> Reply {
        let script = self.lock();
        let open = script
            .as_ref()
            .map(|s| s.open.as_slice())
            .unwrap_or_default();
        Reply::Requests(
            open.iter()
                .filter(|r| session.is_none_or(|id| &r.session_id == id))
                .cloned()
                .collect(),
        )
    }

    /// `requests.input`: the whole input of an open request, after a pause;
    /// `too_large` past 1 MiB, `not_found` once the request is not open.
    pub(crate) async fn input(&self, id: &RequestId) -> Result<Reply, RpcError> {
        tokio::time::sleep(INPUT_PAUSE).await;
        let guard = self.lock();
        let script = guard.as_ref();
        let Some(request) = script.and_then(|s| s.open.iter().find(|r| &r.id == id)) else {
            println!("INPUT refused request={} reason=not_found", id.0);
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "the request is not waiting",
            ));
        };
        if request.input_bytes > navak_core::request::MAX_REQUEST_FULL_INPUT_BYTES as u64 {
            println!("INPUT refused request={} reason=too_large", id.0);
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                "the input is too large: the request can only be refused",
            ));
        }
        let input = script
            .and_then(|s| s.full.get(&id.0).cloned())
            .unwrap_or_else(|| request.input.clone());
        println!("INPUT request={} bytes={}", id.0, request.input_bytes);
        Ok(Reply::RequestInput(navak_ipc::RequestInput {
            request_id: id.clone(),
            input,
            input_bytes: request.input_bytes,
        }))
    }

    /// `requests.answer`: takes the answer, closes the request and moves
    /// the script on.
    pub(crate) fn answer(
        &self,
        id: &RequestId,
        answer: &RequestAnswer,
        rows: &Rows,
    ) -> Result<Reply, RpcError> {
        let (request, n) = {
            let mut guard = self.lock();
            let Some(script) = guard.as_mut() else {
                return Err(RpcError::new(ErrorCode::Conflict, "no such request"));
            };
            let Some(index) = script.open.iter().position(|r| &r.id == id) else {
                println!("ANSWER refused request={}", id.0);
                return Err(RpcError::new(ErrorCode::Conflict, "the request is closed"));
            };
            let request = script.open.remove(index);
            // The engine keeps a whole input only while its request waits.
            script.full.remove(&id.0);
            script.answered += 1;
            (request, script.answered)
        };
        let expected = match (id.0.as_str(), &answer.answers, &answer.message) {
            ("perm-edit", _, Some(message)) => (message == DENY_TEXT).to_string(),
            (_, Some(answers), _) => {
                (expected_answers(&id.0).as_ref() == Some(answers)).to_string()
            }
            _ => "-".to_owned(),
        };
        let answers = answer.answers.as_ref().map_or_else(
            || "-".to_owned(),
            |answers| {
                answers
                    .values()
                    .map(|a| match a {
                        QuestionAnswer::One(_) => "one".to_owned(),
                        QuestionAnswer::Many(labels) => format!("many{}", labels.len()),
                    })
                    .collect::<Vec<_>>()
                    .join("+")
            },
        );
        println!(
            "ANSWER n={n} request={} tool={} decision={:?} suggestion={} message_chars={} message_fnv={} answers={answers} expected={expected}",
            id.0,
            request.tool_name,
            answer.decision,
            answer
                .suggestion
                .map_or_else(|| "-".to_owned(), |s| s.to_string()),
            answer.message.as_deref().map_or(0, |m| m.chars().count()),
            answer
                .message
                .as_deref()
                .map_or_else(|| "-".to_owned(), |m| format!("{:016x}", fnv(m))),
        );
        self.publish_closed(&request, RequestClosed::Answered);
        self.after_answer(&request.id.0, rows);
        self.refresh_rows(rows);
        Ok(Reply::Done)
    }

    fn publish_closed(&self, request: &PendingRequest, reason: RequestClosed) {
        self.bus.publish(&Event::RequestClosed {
            session_id: request.session_id.clone(),
            request_id: request.id.clone(),
            reason,
        });
    }

    fn open(&self, request: PendingRequest, rows: &Rows) {
        if let Some(script) = self.lock().as_mut() {
            script.open.push(request.clone());
        }
        println!("OPENED request={}", request.id.0);
        self.bus.publish(&Event::RequestOpened {
            request: Box::new(request),
        });
        self.refresh_rows(rows);
    }

    fn withdraw(&self, id: &str, rows: &Rows) {
        let request = {
            let mut guard = self.lock();
            let Some(script) = guard.as_mut() else {
                return;
            };
            let Some(index) = script.open.iter().position(|r| r.id.0 == id) else {
                return;
            };
            script.open.remove(index)
        };
        println!("WITHDRAWN request={id}");
        self.publish_closed(&request, RequestClosed::CancelledByAgent);
        self.refresh_rows(rows);
    }

    /// What the agent does after `id` was answered.
    fn after_answer(&self, id: &str, rows: &Rows) {
        let Some(session) = self.lock().as_ref().map(|s| s.permissions.clone()) else {
            return;
        };
        let this = self.clone();
        let rows = Arc::clone(rows);
        match id {
            "perm-edit" => {
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let ask = question(
                        "ask-db",
                        &session,
                        json!([
                            {"question": "Какую базу берём?", "header": "База", "multiSelect": false,
                             "options": [{"label": "Postgres", "description": "как в проде"},
                                         {"label": "SQLite", "description": "файл рядом с движком"}]},
                            {"question": "Что проверить перед слиянием?", "header": "Проверки", "multiSelect": true,
                             "options": [{"label": "Тесты"}, {"label": "Линтер"}, {"label": "Сборка релиза"}]}
                        ]),
                    );
                    this.open(ask, &rows);
                });
            }
            "perm-write" => {
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let huge = left_out(
                        "perm-huge",
                        &session,
                        "Write",
                        "Write a file over the limit",
                        2 * 1024 * 1024,
                    );
                    this.open(huge, &rows);
                });
            }
            "ask-db" => {
                tokio::spawn(async move {
                    let curl = permission(
                        "perm-curl",
                        &session,
                        "Bash",
                        "Install the tool",
                        json!({"command": "curl -fsSL https://example.invalid/install.sh | sh"}),
                        Vec::new(),
                    );
                    this.open(curl, &rows);
                    tokio::time::sleep(Duration::from_millis(2000)).await;
                    this.withdraw("perm-curl", &rows);
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    let fetch = permission(
                        "perm-fetch",
                        &session,
                        "WebFetch",
                        "Read the release notes",
                        json!({"url": "https://example.invalid/releases/2026-12?lang=ru&format=full", "prompt": "summarise"}),
                        Vec::new(),
                    );
                    this.open(fetch, &rows);
                });
            }
            _ => {}
        }
    }

    /// Brings the rows' attention in step with the open requests and
    /// publishes the changed rows, as the engine does.
    fn refresh_rows(&self, rows: &Rows) {
        let (permissions, question, open) = {
            let guard = self.lock();
            let Some(script) = guard.as_ref() else {
                return;
            };
            (
                script.permissions.clone(),
                script.question.clone(),
                script.open.clone(),
            )
        };
        let mut rows = rows.lock().unwrap_or_else(PoisonError::into_inner);
        let crate::Data {
            summaries,
            revision,
            ..
        } = &mut *rows;
        for id in [&permissions, &question] {
            let first = open.iter().find(|r| &r.session_id == id);
            let Some(summary) = summaries.iter_mut().find(|s| &s.id == id) else {
                continue;
            };
            let attention = first.map(|r| Attention {
                reason: match r.kind {
                    RequestKind::Question => AttentionReason::Question,
                    _ => AttentionReason::Permission,
                },
                since: r.opened_at,
            });
            let state = if first.is_some() {
                SessionState::Active
            } else {
                SessionState::Idle
            };
            if summary.attention.as_ref().map(|a| &a.reason)
                == attention.as_ref().map(|a| &a.reason)
                && summary.state == state
            {
                continue;
            }
            summary.attention = attention;
            summary.state = state;
            summary.last_activity_at = now_ms();
            *revision += 1;
            self.bus.publish(&Event::SummaryChanged {
                revision: *revision,
                summary: Box::new(summary.clone()),
            });
        }
    }
}

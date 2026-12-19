//! A stand-in engine for measuring and photographing the window: it answers
//! the handshake, subscriptions, `projects.list` and `sessions.summaries`
//! (protocol 1.4) with made-up sessions, and can keep changing them. It also
//! takes the panel's actions (`sessions.pin`, `sessions.archive`,
//! `sessions.rename`, `sessions.mark_read`): each changes the row, raises
//! the revision and publishes `summary.changed`, as the engine does.
//! Archiving a session that is starting or working is refused with
//! `conflict`, and a title longer than 200 characters with `bad_request`.
//!
//! ```text
//! cargo run --release -p navak-app --example fake_engine -- \\.\pipe\navak-measure \
//!     [--sessions 5000] [--waiting 3] [--working 10] [--churn-ms 500] [--seed 7]
//! ```
//!
//! then start the window with `NAVAK_PIPE` set to the same name (and
//! `--no-engine-start`). Without `--sessions` the list is empty. Sessions
//! come in every state, with Cyrillic and over-long titles; `--churn-ms`
//! changes one random session that often (state, time, last line) and
//! publishes `summary.changed`. Runs until killed; it never touches real
//! sessions or the real engine.
//!
//! The session feed (protocol 1.5, `fake_engine/feed.rs`): every session has
//! a made-up transcript of about `--feed-rows` rows (default 60), read in
//! pages; `--stream-hz` sends that many live events a second (answer
//! pieces, a tool call, the end of a turn, round and round) to the session
//! whose newest page was read last; with `--stream-targets N` (up to 4)
//! to the N sessions read last, in turn, each with a stream of its own (the
//! split window's measurement). `--feed-fail 1` refuses every transcript
//! read, for the error state. `--feed-code 1` makes the transcripts
//! code-rich (`fake_engine/code.rs`): a code block in every answer, one of
//! 2,000 lines, and every kind of tool card. `--feed-media 1` puts diffs and
//! pictures in (`fake_engine/media.rs`) and serves `sessions.image`: as
//! files in a temporary folder of the run (protocol 1.10), or, with
//! `--image-file 0`, refuses files with `unavailable` so the window takes
//! the pictures as bytes, the way it does with an older engine.
//!
//! The message field (`sessions.send`): every message is taken, printed as a
//! `SEND n=` line (counts and a hash, not the text) and put into the session's
//! feed as the user's message, the way the agent echoes it. `--send-fail 1`
//! refuses every message with `unavailable` and prints `SEND refused`, for
//! the error state.
//!
//! Repeatable sends (protocol 1.12): a message under a `client_message_id`
//! already taken is a repeat, printed as `SEND repeat n=` with the number of
//! the first one and answered `already_accepted`; the same id with another
//! text is `conflict`. `--lose-answers N` takes the first N messages and
//! then drops every connection before answering (the server restarts),
//! printing `SEND lost-answer n=`: the window must repeat under the same id.
//! A repeat's answer counts among the N as well, so `--lose-answers 3` loses
//! the first answer and two repeats of the same message.
//! `--old-engine 1` stands for an engine older than 1.12: a message with an
//! id is refused with `unsupported_version`, as the client itself refuses
//! to send one to such an engine, and the window must fall back.
//!
//! The `/` menu (`commands.list`, protocol 1.6): a fixed list of commands and
//! skills of every origin, terminal-only ones included, plus `--commands N`
//! made-up skills for a long list; origin `scanned` for sleeping sessions.
//! `--files-root <folder>` gives every project that folder, for the `@` menu.
//!
//! Attachments (`attachments.put`, `attachments.delete`): a file by path is
//! looked at (missing: `not_found`), bytes are taken in pieces; each stored
//! attachment prints `PUT n=` with its size and how it came, never its name
//! or path. `--attach-limit <bytes>` refuses anything larger with
//! `too_large`, as the engine's limits do.
//!
//! The message queue (`--queue 1`, `fake_engine/queue.rs`): every session
//! starts idle; a message starts a turn that runs until `sessions.interrupt`,
//! and messages sent meanwhile wait in a queue served by `queue.list`,
//! `queue.edit`, `queue.move`, `queue.cancel`, `queue.steer`,
//! `queue.resume` and `sessions.runtime`, with the events the engine sends.
//! `--queue-seed N` starts with a turn running in the session titled
//! "Переподключение к движку" and N messages waiting behind it.
//!
//! Requests of agents (`requests.list`, `requests.answer`, protocol 1.8):
//! `--requests 1` runs the script of `fake_engine/requests.rs` on the two
//! newest waiting sessions and prints an `ANSWER` line per answer taken.
//! `--big-input 1` runs its other script instead: a file write whose input
//! is too large for the announcement, read whole by `requests.input`
//! (protocol 1.13, each read printed as an `INPUT` line), then one larger
//! than the engine hands out (`too_large`).
//!
//! Session settings (`sessions.get`, `sessions.configure`, `models.list`,
//! `agents.list`, `mcp.profiles`, `fake_engine/switches.rs`) for the
//! switches under the field; each change prints a `SWITCH op=` line.
//!
//! Task lists and suggestions (`--tasks N`, `fake_engine/tasks.rs`): every
//! transcript ends with a list of `N` tasks in progress; each message sent
//! gets a turn that finishes the list, then a late suggestion for the turn
//! before and, except after the second message, one for this turn
//! (`session.prompt_suggestion`), printed as `SUGGEST` lines.
//!
//! The right-hand panel (`fake_engine/panels.rs`): six MCP servers in every
//! state for `mcp.status`, `mcp.calls`, `mcp.restart` (slow:
//! `--mcp-restart-ms`, 3 000 by default), `mcp.stop`, `mcp.release`, and a
//! made-up `resources.snapshot` of the living sessions; `sessions.sleep` and
//! `sessions.kill` put a session to sleep. Each prints an `MCP op=` or `RES`
//! line.

#[path = "fake_engine/artifacts.rs"]
mod artifacts;
#[path = "fake_engine/code.rs"]
mod code;
#[path = "fake_engine/feed.rs"]
mod feed;
#[path = "fake_engine/knowledge.rs"]
mod knowledge;
#[path = "fake_engine/mask_frame.rs"]
mod mask_frame;
#[path = "fake_engine/media.rs"]
mod media;
#[path = "fake_engine/outward.rs"]
mod outward;
#[path = "fake_engine/overview.rs"]
mod overview;
#[path = "fake_engine/panels.rs"]
mod panels;
#[path = "fake_engine/providers.rs"]
mod providers;
#[path = "fake_engine/queue.rs"]
mod queue;
#[path = "fake_engine/requests.rs"]
mod requests;
#[path = "fake_engine/rules.rs"]
mod rules;
#[path = "fake_engine/screens.rs"]
mod screens;
#[path = "fake_engine/switches.rs"]
mod switches;
#[path = "fake_engine/tails.rs"]
mod tails;
#[path = "fake_engine/tasks.rs"]
mod tasks;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use navak_core::model::{
    AgentKind, Attention, AttentionReason, Project, ProjectId, Session, SessionClass, SessionId,
    SessionOrigin, SessionState, SessionSummary, SummaryOrder,
};
use navak_ipc::{
    Call, ConnectionContext, ErrorCode, Event, EventBus, Handler, ListSummaries, Reply, RpcError,
    Server, ServerConfig, SummaryPage, SummaryView,
};

/// The engine's limit on a title, in characters after collapsing whitespace.
const MAX_TITLE_CHARS: usize = 200;

const PROJECTS: [&str; 8] = [
    "navak",
    "ledger-app",
    "harbor-api",
    "лоция",
    "atlas-web",
    "мост",
    "очень-длинное-имя-проекта-для-проверки-обрезки",
    "notes",
];

const TITLES: [&str; 16] = [
    "Ревью PR #{n}: очередь сообщений",
    "Переподключение к движку",
    "Миграция на Postgres 17",
    "Карточки инструментов в ленте",
    "Импорт кодов авиакомпаний",
    "Шлюз MCP: профили",
    "Нестабильный тест в CI",
    "Тест контраста токенов",
    "Палитра команд Ctrl+K",
    "Отчёт по заказам за ноябрь",
    "Fix the flaky retry test on Windows",
    "Очень длинное название сессии, которое не помещается в панель и должно обрезаться многоточием",
    "Ёлка: проверка «ё» и й в заголовке №{n}",
    "Refactor the summary pager to use cursors",
    "Сжатие истории: 9,4 ГБ → индекс",
    "Session {n}",
];

const PREVIEWS: [&str; 10] = [
    "Готово: тесты проходят",
    "Спрашивает: смержить в main?",
    "cargo clippy --workspace",
    "Пишет тесты формы",
    "План из шести шагов",
    "Done, the report is in reports/",
    "Нужно решение по схеме: два варианта в описании, какой берём для миграции?",
    "Читаю crates/navak-app/src/sidebar/mod.rs",
    "Готово: 24 пары прошли",
    "Разрешить git push в origin?",
];

const ERRORS: [&str; 3] = [
    "Процесс завершился с кодом 1",
    "Нет связи с GitHub",
    // The engine's own words, which the window shows in its language.
    "the agent process exited unexpectedly (exit code: 1)",
];

#[derive(Debug)]
struct Options {
    pipe: String,
    sessions: usize,
    waiting: usize,
    working: usize,
    churn: Option<Duration>,
    seed: u64,
    feed_rows: usize,
    mask_values: Option<usize>,
    stream_hz: u64,
    feed_fail: bool,
    feed_code: bool,
    feed_media: bool,
    image_file: bool,
    send_fail: bool,
    old_engine: bool,
    lose_answers: u64,
    commands: usize,
    files_root: Option<String>,
    attach_limit: Option<u64>,
    queue: bool,
    requests: bool,
    big_input: bool,
    tasks: usize,
    mcp_restart_ms: u64,
    stream_targets: usize,
    /// Three Codex sessions on top (`--codex 1`): `Codex · auto`, `Codex ·
    /// full access` and `Codex · sandbox` (failed: its sandbox is not set up).
    codex: bool,
    /// Codex's CLI is not found (`--codex-missing 1`): its model list is the
    /// engine's empty fallback with the note that says so.
    codex_missing: bool,
    /// The outbox and the checks of changes answer with made-up entries
    /// and runs (`--outward 1`).
    outward: bool,
    voice_fixture: bool,
    /// No agent CLI is found (`--no-cli 1`): `agents.list` says so of each.
    no_cli: bool,
    /// Every provider is connected (`--providers-ok 1`).
    providers_ok: bool,
    /// Linked fixture chat with a transcription provider (`--telegram-linked 1`).
    telegram_linked: bool,
    /// One agent the user added (ACP) is listed (`--acp-agent 1`).
    acp_agent: bool,
    /// Answers `rules.*` with a made-up set of tool rules (`--rules 1`).
    rules: bool,
    /// Messages waiting behind a running turn in the session titled
    /// "Переподключение к движку" (`--queue-seed N`, implies `--queue 1`).
    queue_seed: usize,
}

fn parse() -> Result<Options, String> {
    let mut args = std::env::args().skip(1);
    let pipe = args
        .next()
        .ok_or("usage: fake_engine <pipe name, \\\\.\\pipe\\…> [--sessions N] [--waiting N] [--working N] [--churn-ms MS] [--seed N]")?;
    let mut options = Options {
        pipe,
        sessions: 0,
        waiting: 3,
        working: 10,
        churn: None,
        seed: 7,
        feed_rows: 60,
        mask_values: None,
        stream_hz: 0,
        feed_fail: false,
        feed_code: false,
        feed_media: false,
        image_file: true,
        send_fail: false,
        old_engine: false,
        lose_answers: 0,
        commands: 0,
        files_root: None,
        attach_limit: None,
        queue: false,
        requests: false,
        big_input: false,
        tasks: 0,
        mcp_restart_ms: 3_000,
        stream_targets: 1,
        codex: false,
        codex_missing: false,
        outward: false,
        voice_fixture: false,
        no_cli: false,
        providers_ok: false,
        telegram_linked: false,
        acp_agent: false,
        rules: false,
        queue_seed: 0,
    };
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(format!("{flag} needs a value"))?;
        if flag == "--files-root" {
            options.files_root = Some(value);
            continue;
        }
        let number = value
            .parse::<u64>()
            .map_err(|_| format!("{flag}: not a number: {value}"))?;
        match flag.as_str() {
            "--sessions" => options.sessions = number as usize,
            "--waiting" => options.waiting = number as usize,
            "--working" => options.working = number as usize,
            "--churn-ms" => options.churn = Some(Duration::from_millis(number)),
            "--seed" => options.seed = number,
            "--feed-rows" => options.feed_rows = number as usize,
            "--mask-values" if matches!(number, 0 | 50) => {
                options.mask_values = Some(number as usize)
            }
            "--stream-hz" => options.stream_hz = number,
            "--stream-targets" => options.stream_targets = (number as usize).clamp(1, 4),
            "--feed-fail" => options.feed_fail = number != 0,
            "--feed-code" => options.feed_code = number != 0,
            "--feed-media" => options.feed_media = number != 0,
            "--image-file" => options.image_file = number != 0,
            "--send-fail" => options.send_fail = number != 0,
            "--old-engine" => options.old_engine = number != 0,
            "--lose-answers" => options.lose_answers = number,
            "--commands" => options.commands = number as usize,
            "--attach-limit" => options.attach_limit = Some(number),
            "--queue" => options.queue = number != 0,
            "--requests" => options.requests = number != 0,
            "--big-input" => options.big_input = number != 0,
            "--tasks" => options.tasks = number as usize,
            "--mcp-restart-ms" => options.mcp_restart_ms = number,
            "--codex" => options.codex = number != 0,
            "--codex-missing" => options.codex_missing = number != 0,
            "--outward" => options.outward = number != 0,
            "--voice-fixture" => options.voice_fixture = number != 0,
            "--no-cli" => options.no_cli = number != 0,
            "--providers-ok" => options.providers_ok = number != 0,
            "--telegram-linked" => options.telegram_linked = number != 0,
            "--acp-agent" => options.acp_agent = number != 0,
            "--rules" => options.rules = number != 0,
            "--queue-seed" => {
                options.queue_seed = number as usize;
                options.queue = true;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(options)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

struct Data {
    /// Newest first by creation, like `order: created`.
    summaries: Vec<SessionSummary>,
    projects: Vec<Project>,
    revision: u64,
}

fn title(rng: &mut fastrand::Rng, n: usize) -> String {
    TITLES[rng.usize(..TITLES.len())].replace("{n}", &n.to_string())
}

fn generate(options: &Options) -> Data {
    let mut rng = fastrand::Rng::with_seed(options.seed);
    let now = now_ms();
    let projects: Vec<Project> = PROJECTS
        .iter()
        .enumerate()
        .map(|(index, name)| Project {
            id: ProjectId(index as i64 + 1),
            path: options
                .files_root
                .clone()
                .unwrap_or_else(|| format!("C:\\Projects\\{name}")),
            name: (*name).to_owned(),
            hidden: None,
        })
        .collect();
    let mut summaries = Vec::with_capacity(options.sessions);
    let mut activity = now;
    for n in 0..options.sessions {
        // Older sessions further down; gaps from minutes to days.
        activity -= rng.i64(20_000..if n < 50 { 900_000 } else { 9_000_000 });
        let (state, attention, preview) = if n < options.waiting {
            let reason = if n % 3 == 2 {
                AttentionReason::Failed
            } else {
                AttentionReason::TurnFinished
            };
            let attention = Attention {
                reason,
                since: activity,
            };
            (
                SessionState::Idle,
                Some(attention),
                PREVIEWS[rng.usize(..PREVIEWS.len())],
            )
        } else if n < options.waiting + options.working {
            let state = if n % 4 == 0 {
                SessionState::Waking
            } else {
                SessionState::Active
            };
            (state, None, PREVIEWS[rng.usize(..PREVIEWS.len())])
        } else if rng.u8(..100) < 2 {
            (
                SessionState::Failed,
                None,
                ERRORS[rng.usize(..ERRORS.len())],
            )
        } else if rng.bool() {
            (
                SessionState::Asleep,
                None,
                PREVIEWS[rng.usize(..PREVIEWS.len())],
            )
        } else {
            (
                SessionState::Idle,
                None,
                PREVIEWS[rng.usize(..PREVIEWS.len())],
            )
        };
        summaries.push(SessionSummary {
            provider: None,
            id: SessionId(format!("fake-{:05}-{:08x}", n, rng.u32(..))),
            agent: if n % 9 == 4 {
                AgentKind::Codex
            } else {
                AgentKind::Claude
            },
            project_id: projects[rng.usize(..projects.len())].id,
            title: title(&mut rng, n),
            state,
            attention,
            pinned: n % 97 == 5,
            archived: false,
            created_at: activity - rng.i64(0..3_600_000),
            last_activity_at: activity,
            preview: (n % 11 != 3).then(|| preview.to_owned()),
        });
    }
    if options.codex {
        summaries.extend(switches::codex_sessions(projects[0].id, now));
    }
    summaries.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
    Data {
        summaries,
        projects,
        revision: 1_000,
    }
}

struct Fake {
    data: Arc<Mutex<Data>>,
    bus: EventBus,
    feeds: feed::Feeds,
    feed_fail: bool,
    /// Pictures as files, when they are served so.
    spool: Option<media::Spool>,
    /// Refuse every message (`--send-fail 1`).
    send_fail: bool,
    /// Messages taken so far.
    sent: std::sync::atomic::AtomicI64,
    /// Refuse messages with an id, as an engine before 1.12.
    old_engine: bool,
    /// Answers still to lose.
    lose_answers: std::sync::atomic::AtomicU64,
    /// Drops every connection: the server restarts.
    restart: tokio::sync::Notify,
    /// Messages by `(session, client id)`: text and the reply's item.
    by_id: Mutex<
        std::collections::HashMap<(SessionId, String), (String, navak_core::model::QueueItem)>,
    >,
    /// Projects with a running synthetic preview. The fixture launch is pre-approved.
    preview_projects: Mutex<std::collections::HashMap<String, navak_ipc::PreviewRestartTarget>>,
    /// Made-up skills on top of the fixed list.
    extra_commands: usize,
    /// Attachments stored: id → bytes so far.
    attachments: Mutex<std::collections::HashMap<String, u64>>,
    /// Refuse attachments over this many bytes.
    attach_limit: Option<u64>,
    /// The message queue, with `--queue 1`.
    queues: Option<queue::Queues>,
    /// The made-up agent's requests (`--requests 1`).
    requests: requests::Requests,
    /// The sessions' settings (model, effort, mode, MCP profile).
    switches: switches::Switches,
    /// Codex's CLI is not found (`--codex-missing 1`).
    codex_missing: bool,
    outward: bool,
    voice_fixture: bool,
    /// No agent CLI is found (`--no-cli 1`).
    no_cli: bool,
    /// The tool rules, with `--rules 1`.
    rules: Option<rules::Rules>,
    devices: screens::Devices,
    artifact_bin: Mutex<std::collections::HashSet<String>>,
    artifact_publications: artifacts::Publications,
    /// The made-up model providers.
    providers: providers::Providers,
    telegram_linked: bool,
    /// The agents the user added (ACP).
    acp: providers::AcpAgents,
    /// Tasks per list (`--tasks N`); 0: no lists, no suggestions.
    tasks: usize,
    /// The MCP gateway and the process snapshot.
    gateway: panels::Gateway,
    connector_linked: std::sync::atomic::AtomicBool,
    slack_configured: std::sync::atomic::AtomicBool,
    slack_linked: std::sync::atomic::AtomicBool,
}

/// What `send` asks of the handler besides its answer.
enum Sent {
    /// Answer.
    Answer(Box<Reply>),
    /// Taken, but drop the connections instead of answering.
    LoseAnswer,
}

/// The full record the engine answers an action with, from a list row.
fn session_of(summary: &SessionSummary) -> Session {
    Session {
        provider: None,
        failure: None,
        id: summary.id.clone(),
        agent: summary.agent,
        agent_session_id: None,
        project_id: summary.project_id,
        cwd: String::new(),
        title: summary.title.clone(),
        state: summary.state,
        class: SessionClass::Interactive,
        origin: SessionOrigin::Navak,
        model: None,
        effort: None,
        permission_mode: None,
        transcript_path: None,
        last_error: switches::last_error(&summary.id),
        created_at: summary.created_at,
        last_activity_at: summary.last_activity_at,
        queued: 0,
        mcp_profile: None,
        custom_title: None,
        pinned: summary.pinned,
        archived: summary.archived,
        unread_since: summary.attention.as_ref().map(|attention| attention.since),
        worktree: None,
        handoff_from: None,
    }
}

impl Fake {
    /// `sessions.send`: takes the message and echoes it into the feed.
    fn send(&self, message: navak_ipc::SendMessage) -> Result<Sent, RpcError> {
        if self.old_engine && message.client_message_id.is_some() {
            println!("SEND unsupported session={}", message.id.0);
            return Err(RpcError::new(
                ErrorCode::UnsupportedVersion,
                "this engine speaks protocol 1.11: no client_message_id (--old-engine)",
            ));
        }
        if let Some(client_id) = &message.client_message_id {
            let key = (message.id.clone(), client_id.clone());
            let known = self
                .by_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&key)
                .cloned();
            if let Some((text, item)) = known {
                if text != message.text {
                    return Err(RpcError::new(
                        ErrorCode::Conflict,
                        format!(
                            "client message id {client_id} already names another message of this session (other text or attachments)"
                        ),
                    ));
                }
                println!("SEND repeat n={} session={}", item.id.0, message.id.0);
                if self.lose_one() {
                    println!("SEND lost-answer n={}", item.id.0);
                    return Ok(Sent::LoseAnswer);
                }
                return Ok(Sent::Answer(Box::new(Reply::Sent(navak_ipc::SentItem {
                    item,
                    already_accepted: true,
                }))));
            }
        }
        if self.send_fail {
            println!(
                "SEND refused session={} chars={}",
                message.id.0,
                message.text.chars().count()
            );
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "messages are refused (--send-fail)",
            ));
        }
        let known = self
            .data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .summaries
            .iter()
            .any(|summary| summary.id == message.id);
        if !known {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("no session {}", message.id.0),
            ));
        }
        let n = self.sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        // FNV-1a: a check compares texts without printing them.
        let hash = message
            .text
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        println!(
            "SEND n={n} session={} chars={} bytes={} lines={} steer={} delivery={:?} attachments={} fnv={hash:016x}",
            message.id.0,
            message.text.chars().count(),
            message.text.len(),
            message.text.lines().count(),
            message.steer,
            message.delivery,
            message.attachments.len(),
        );
        let item = if let Some(queues) = &self.queues {
            let delivery = message.delivery.unwrap_or(if message.steer {
                navak_core::model::DeliveryMode::Steer
            } else {
                navak_core::model::DeliveryMode::AfterTurn
            });
            let (item, effects) = queues.send(&message.id, message.text.clone(), delivery)?;
            self.apply_effects(effects);
            item
        } else {
            self.echo(&message.id, &message.text, n);
            navak_core::model::QueueItem {
                id: navak_core::model::QueueItemId(n),
                session_id: message.id.clone(),
                position: n,
                text: message.text.clone(),
                status: navak_core::model::QueueStatus::Sending,
                created_at: now_ms(),
                attachments: Vec::new(),
                delivery: message.delivery.unwrap_or_default(),
                delivered_at: None,
                taken_at: None,
            }
        };
        if let Some(client_id) = message.client_message_id {
            self.by_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert((message.id, client_id), (message.text, item.clone()));
            let lose = self.lose_one();
            if lose {
                println!("SEND lost-answer n={n}");
                return Ok(Sent::LoseAnswer);
            }
            return Ok(Sent::Answer(Box::new(Reply::Sent(navak_ipc::SentItem {
                item,
                already_accepted: false,
            }))));
        }
        Ok(Sent::Answer(Box::new(Reply::QueueItem(item))))
    }

    /// `attachments.put`: stores a file by path or a piece of bytes.
    fn put(&self, put: navak_ipc::PutAttachment) -> Result<Reply, RpcError> {
        use base64::Engine as _;
        let (added, by) = match (&put.path, &put.data) {
            (Some(path), None) => {
                let meta = std::fs::symlink_metadata(path)
                    .map_err(|_| RpcError::new(ErrorCode::NotFound, "no such file"))?;
                if !meta.is_file() {
                    return Err(RpcError::bad_request("not a regular file"));
                }
                (meta.len(), "path")
            }
            (None, Some(data)) => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(|_| RpcError::bad_request("not base64"))?;
                (bytes.len() as u64, "data")
            }
            _ => return Err(RpcError::bad_request("give a path or data")),
        };
        let mut stored = self
            .attachments
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let id = match &put.upload {
            Some(id) => id.clone(),
            None => format!("att-{}", stored.len() + 1),
        };
        let total = stored.get(&id).copied().unwrap_or(0) + added;
        if self.attach_limit.is_some_and(|limit| total > limit) {
            stored.remove(&id);
            println!("PUT refused bytes={total}");
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                "larger than this engine takes (--attach-limit)",
            ));
        }
        stored.insert(id.clone(), total);
        if put.last {
            println!("PUT n={} bytes={total} by={by}", stored.len());
        }
        Ok(Reply::Attachment(navak_core::model::Attachment {
            id,
            name: put.name.unwrap_or_else(|| "file".to_owned()),
            kind: navak_core::model::AttachmentKind::File,
            media_type: "application/octet-stream".to_owned(),
            bytes: total,
            width: None,
            height: None,
            pending: !put.last,
        }))
    }

    /// Takes one of the answers still to lose, if any are left.
    fn lose_one(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let mut left = self.lose_answers.load(Relaxed);
        loop {
            let Some(next) = left.checked_sub(1) else {
                return false;
            };
            match self
                .lose_answers
                .compare_exchange(left, next, Relaxed, Relaxed)
            {
                Ok(_) => return true,
                Err(now) => left = now,
            }
        }
    }

    /// `commands.list`: a fixed list of every origin, plus made-up skills.
    fn commands(&self, session: Option<&SessionId>) -> Result<Reply, RpcError> {
        use navak_core::model::{CommandEntry, CommandKind, CommandSource, CommandsOrigin};
        let asleep = session.is_some_and(|id| {
            self.data
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .summaries
                .iter()
                .any(|s| &s.id == id && s.state == SessionState::Asleep)
        });
        let entry =
            |name: &str, kind, source, description: &str, hint: Option<&str>| CommandEntry {
                name: name.to_owned(),
                kind,
                description: Some(description.to_owned()),
                argument_hint: hint.map(str::to_owned),
                source,
                terminal_only: matches!(name, "doctor" | "color"),
            };
        let mut commands = vec![
            entry(
                "deep-research",
                CommandKind::Skill,
                CommandSource::User,
                "Исследование с источниками",
                None,
            ),
            entry(
                "design",
                CommandKind::Skill,
                CommandSource::User,
                "Design a screen",
                None,
            ),
            entry(
                "ёлка-проверка",
                CommandKind::Skill,
                CommandSource::Project,
                "Проверка «ё» в поиске",
                None,
            ),
            entry(
                "deploy",
                CommandKind::Command,
                CommandSource::Project,
                "Выкатка на стенд",
                Some("[env]"),
            ),
            entry(
                "review",
                CommandKind::Command,
                CommandSource::Agent,
                "Review a pull request",
                Some("[pr-number]"),
            ),
            entry(
                "compact",
                CommandKind::Command,
                CommandSource::Agent,
                "Сжать разговор",
                Some("[instructions]"),
            ),
            entry(
                "model",
                CommandKind::Command,
                CommandSource::Agent,
                "Switch the model",
                Some("[model]"),
            ),
            entry(
                "doctor",
                CommandKind::Command,
                CommandSource::Agent,
                "Terminal only",
                None,
            ),
            entry(
                "color",
                CommandKind::Command,
                CommandSource::Agent,
                "Terminal only",
                None,
            ),
        ];
        commands.extend((0..self.extra_commands).map(|n| {
            entry(
                &format!("skill-{n:05}"),
                CommandKind::Skill,
                CommandSource::User,
                "Made-up skill",
                None,
            )
        }));
        let capabilities = navak_core::model::AgentCapabilities {
            commands: true,
            ..navak_core::model::AgentCapabilities::default()
        };
        Ok(Reply::Commands(navak_ipc::CommandList {
            origin: if asleep {
                CommandsOrigin::Scanned
            } else {
                CommandsOrigin::Live
            },
            commands,
            capabilities,
        }))
    }

    /// The agent took `text`: it shows in the feed as the user's message.
    fn echo(&self, session: &SessionId, text: &str, n: i64) {
        let event = navak_core::event::AgentEvent::UserMessage {
            id: Some(format!("sent-{n}")),
            text: text.to_owned(),
            truncated: None,
            images: Vec::new(),
        };
        self.feeds.record(session, &event);
        self.bus.publish(&Event::SessionEvent {
            session_id: session.clone(),
            event,
            seq: None,
            at: Some(now_ms()),
        });
        if self.tasks > 0 {
            for event in tasks::reply_turn(n, self.tasks) {
                self.feeds.record(session, &event);
                self.bus.publish(&Event::SessionEvent {
                    session_id: session.clone(),
                    event,
                    seq: None,
                    at: Some(now_ms()),
                });
            }
            for (text, turn_id) in tasks::suggestions(n) {
                println!(
                    "SUGGEST n={n} turn={turn_id} chars={}",
                    text.chars().count()
                );
                self.bus.publish(&Event::SessionPromptSuggestion {
                    session_id: session.clone(),
                    text: text.to_owned(),
                    turn_id: Some(turn_id),
                });
            }
        }
    }

    /// Publishes what a queue change did: the turn's state in the list,
    /// the messages the agent took, then the queue's events.
    fn apply_effects(&self, effects: queue::Effects) {
        if let Some((session, turn)) = effects.turn {
            let state = if turn {
                SessionState::Active
            } else {
                SessionState::Idle
            };
            // A session the list does not know has nothing to change.
            let _ = self.act(
                &session,
                |_| Ok(()),
                |s| {
                    s.state = state;
                    s.attention = None;
                },
            );
        }
        for (session, text) in effects.echo {
            let n = self.sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            self.echo(&session, &text, n);
        }
        for event in effects.events {
            self.bus.publish(&event);
        }
    }

    /// The queue calls, with `--queue 1`.
    fn queue_call(&self, queues: &queue::Queues, call: Call) -> Result<Reply, RpcError> {
        let item = |result: Result<(navak_core::model::QueueItem, queue::Effects), RpcError>| {
            let (item, effects) = result?;
            self.apply_effects(effects);
            Ok(Reply::QueueItem(item))
        };
        match call {
            // From 1.13 the window reads open items only; the history of an
            // older read stays as it was.
            Call::QueueList(query) => {
                let items = queues.list(&query.session_id).0;
                match query.open_only {
                    None => Ok(Reply::QueueItems(items)),
                    Some(open_only) => Ok(Reply::QueueList(navak_ipc::QueueList {
                        items: items
                            .into_iter()
                            .filter(|item| {
                                !open_only
                                    || matches!(
                                        item.status,
                                        navak_core::model::QueueStatus::Queued
                                            | navak_core::model::QueueStatus::Sending
                                    )
                            })
                            .collect(),
                        truncated: false,
                    })),
                }
            }
            Call::SessionsRuntime(query) => Ok(Reply::SessionRuntime(queues.list(&query.id).1)),
            Call::QueueEdit(edit) => item(queues.edit(edit.item_id, edit.text)),
            Call::QueueMove(moved) => item(queues.move_to(moved.item_id, moved.position)),
            Call::QueueCancel(cancel) => item(queues.cancel(cancel.item_id)),
            Call::QueueSteer(steer) => item(queues.steer(steer.item_id)),
            Call::QueueResume(resume) => {
                self.apply_effects(queues.resume(&resume.id));
                Ok(Reply::Done)
            }
            Call::SessionsInterrupt(stop) => {
                self.apply_effects(queues.interrupt(&stop.id, stop.resume_queue));
                Ok(Reply::Done)
            }
            other => Err(RpcError::bad_request(format!(
                "the fake engine does not implement {}",
                other.method()
            ))),
        }
    }

    fn page(&self, query: &ListSummaries) -> Result<SummaryPage, RpcError> {
        let data = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rows: Vec<&SessionSummary> = data
            .summaries
            .iter()
            .filter(|summary| match query.view {
                SummaryView::Active => !summary.archived,
                SummaryView::Archived => summary.archived,
                SummaryView::All => true,
            })
            .filter(|summary| query.project_id.is_none_or(|id| summary.project_id == id))
            .collect();
        if query.order == SummaryOrder::Activity {
            rows.sort_by(|a, b| {
                b.last_activity_at
                    .cmp(&a.last_activity_at)
                    .then(a.id.cmp(&b.id))
            });
        }
        let start = match &query.cursor {
            None => 0,
            Some(cursor) => cursor
                .parse::<usize>()
                .map_err(|_| RpcError::bad_request("bad cursor"))?,
        };
        let limit = query.limit.min(2000) as usize;
        let end = (start + limit).min(rows.len());
        let summaries: Vec<SessionSummary> = rows
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .map(|summary| (*summary).clone())
            .collect();
        Ok(SummaryPage {
            next_cursor: (limit > 0 && end < rows.len()).then(|| end.to_string()),
            total: rows.len() as u64,
            revision: data.revision,
            summaries,
        })
    }

    /// Applies one action to a row, publishes the change and answers with
    /// the session; `check` may refuse it first.
    fn act(
        &self,
        id: &SessionId,
        check: impl FnOnce(&SessionSummary) -> Result<(), RpcError>,
        edit: impl FnOnce(&mut SessionSummary),
    ) -> Result<Reply, RpcError> {
        let mut data = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        let summary = data
            .summaries
            .iter_mut()
            .find(|summary| &summary.id == id)
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no session {}", id.0)))?;
        check(summary)?;
        edit(summary);
        let changed = summary.clone();
        data.revision += 1;
        let revision = data.revision;
        drop(data);
        let session = session_of(&changed);
        self.bus.publish(&Event::SummaryChanged {
            revision,
            summary: Box::new(changed),
        });
        Ok(Reply::Session(Box::new(session)))
    }

    /// Changes one session the way a real turn would and returns the event.
    fn churn(&self, rng: &mut fastrand::Rng) -> Option<Event> {
        let mut data = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        if data.summaries.is_empty() {
            return None;
        }
        let index = rng.usize(..data.summaries.len().min(200));
        data.revision += 1;
        let revision = data.revision;
        let summary = &mut data.summaries[index];
        let now = now_ms();
        summary.last_activity_at = now;
        match (summary.state, summary.attention.is_some()) {
            (SessionState::Active | SessionState::Waking, _) => {
                summary.state = SessionState::Idle;
                summary.attention = Some(Attention {
                    reason: AttentionReason::TurnFinished,
                    since: now,
                });
                summary.preview = Some(PREVIEWS[rng.usize(..PREVIEWS.len())].to_owned());
            }
            (_, true) => {
                summary.attention = None;
                summary.state = SessionState::Active;
            }
            _ => summary.state = SessionState::Active,
        }
        Some(Event::SummaryChanged {
            revision,
            summary: Box::new(summary.clone()),
        })
    }
}

impl Fake {
    /// The full record of a listed session.
    fn row(&self, id: &SessionId) -> Result<Session, RpcError> {
        let data = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        data.summaries
            .iter()
            .find(|summary| &summary.id == id)
            .map(session_of)
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no session {}", id.0)))
    }

    /// The first listed session: the stand-in replies belong to it.
    fn first_session(&self) -> SessionId {
        let data = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        data.summaries
            .first()
            .map_or_else(|| SessionId("s".to_owned()), |summary| summary.id.clone())
    }
}

impl Handler for Fake {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::ProjectsList => {
                let data = self.data.lock().unwrap_or_else(PoisonError::into_inner);
                Ok(Reply::Projects(data.projects.clone()))
            }
            Call::SessionsSummaries(query) => self.page(&query).map(Reply::SummaryPage),
            Call::SessionsPin(pin) => self.act(&pin.id, |_| Ok(()), |s| s.pinned = pin.pinned),
            Call::SessionsArchive(archive) => self.act(
                &archive.id,
                |s| match s.state {
                    SessionState::Waking | SessionState::Active if archive.archived => {
                        Err(RpcError::new(
                            ErrorCode::Conflict,
                            format!("session {} is running a turn", s.id.0),
                        ))
                    }
                    _ => Ok(()),
                },
                |s| s.archived = archive.archived,
            ),
            Call::SessionsRename(rename) => {
                let title = rename
                    .title
                    .map(|title| title.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|title| !title.is_empty());
                if title
                    .as_ref()
                    .is_some_and(|title| title.chars().count() > MAX_TITLE_CHARS)
                {
                    return Err(RpcError::bad_request(format!(
                        "the title is longer than {MAX_TITLE_CHARS} characters"
                    )));
                }
                self.act(
                    &rename.id,
                    |_| Ok(()),
                    move |s| {
                        // The automatic title of a made-up session is its number.
                        s.title = title.unwrap_or_else(|| {
                            format!("Session {}", s.id.0.get(5..10).unwrap_or_default())
                        });
                    },
                )
            }
            Call::SessionsMarkRead(read) => self.act(&read.id, |_| Ok(()), |s| s.attention = None),
            Call::SessionsTranscript(_) if self.feed_fail => Err(RpcError::new(
                ErrorCode::Internal,
                "the transcript cannot be read (--feed-fail)",
            )),
            Call::SessionsTranscript(query) => self
                .feeds
                .page(&self.bus, &query.id, query.before.as_deref(), query.limit)
                .map(Reply::Transcript),
            Call::SessionsImage(query) if query.as_file => match &self.spool {
                Some(spool) => spool
                    .image_file(query.id.as_str(), &query.image_id)
                    .map(Reply::ImageFile),
                None => Err(RpcError::new(
                    ErrorCode::Unavailable,
                    "pictures are not served as files (--image-file 0)",
                )),
            },
            Call::SessionsImage(query) => media::image(&query.image_id).map(Reply::Image),
            Call::SessionsSend(message) => match self.send(message)? {
                Sent::Answer(reply) => Ok(*reply),
                Sent::LoseAnswer => {
                    // Taken; the answer never comes: every connection drops.
                    self.restart.notify_one();
                    std::future::pending().await
                }
            },
            Call::CommandsList(query) => self.commands(query.session_id.as_ref()),
            Call::AttachmentsPut(put) => self.put(put),
            Call::AttachmentsDelete(reference) => {
                let existed = self
                    .attachments
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&reference.id)
                    .is_some();
                println!("PUT deleted={existed}");
                Ok(Reply::Flag(existed))
            }
            Call::RequestsList(query) => Ok(self.requests.list(query.session_id.as_ref())),
            Call::RequestsInput(query) => self.requests.input(&query.request_id).await,
            Call::RequestsAnswer(answer) => {
                self.requests
                    .answer(&answer.request_id, &answer.answer, &self.data)
            }
            Call::SessionsToolOutput(query) => self
                .feeds
                .tool_output(&query.id, &query.tool_use_id)
                .map(Reply::ToolOutput),
            Call::SessionsGet(reference) => self
                .row(&reference.id)
                .map(|session| Reply::Session(Box::new(self.switches.session(session)))),
            Call::SessionsConfigure(change) => {
                let session = self.switches.session(self.row(&change.id)?);
                self.switches.configure(&self.bus, session, change)
            }
            Call::ModelsList(query) => Ok(Reply::Models(switches::models(
                query.agent,
                self.codex_missing,
            ))),
            Call::AgentsList => {
                let mut agents = switches::agents(self.no_cli, self.codex_missing);
                agents.extend(self.acp.list());
                Ok(Reply::Agents(agents))
            }
            Call::AgentsAcpRemove(remove) => Ok(self.acp.remove(remove.agent)),
            // The snapshots of the new-session dialog: a stand-in OpenCode.
            Call::AgentsAcpCheck(_) => Ok(Reply::AcpChecked(Box::new(navak_ipc::AcpChecked {
                name: Some("OpenCode".to_owned()),
                version: Some("1.19.6".to_owned()),
                images: true,
                resume: true,
                runs_unasked: true,
                id: navak_core::model::AgentKind::parse("opencode")
                    .map_err(|err| RpcError::bad_request(err.to_string()))?,
            }))),
            Call::McpProfiles => Ok(Reply::McpProfiles(switches::profiles())),
            Call::McpConfig => Ok(self.gateway.config()),
            Call::McpStatus => Ok(self.gateway.status()),
            Call::ConfigureSlack(app) => {
                if self.slack_linked.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(RpcError::conflict("connection is active"));
                }
                if app.client_id.expose().is_empty() || app.client_secret.expose().is_empty() {
                    return Err(RpcError::bad_request("missing fixture application"));
                }
                self.slack_configured
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                Ok(Reply::ConnectorStatus(navak_ipc::ConnectorStatus {
                    phase: navak_ipc::ConnectorPhase::Idle,
                    attempt: None,
                }))
            }
            Call::ConnectorStatus(ref selected) | Call::ConnectorStart(ref selected) => {
                use navak_ipc::{Connector, ConnectorPhase, ConnectorStarted, ConnectorStatus};
                use std::sync::atomic::Ordering::Relaxed;
                let starting = matches!(&call, Call::ConnectorStart(_));
                let phase = match selected.connector {
                    Connector::Slack if !self.slack_configured.load(Relaxed) => {
                        ConnectorPhase::SetupRequired
                    }
                    entry => {
                        let linked = match entry {
                            Connector::Slack => &self.slack_linked,
                            Connector::Linear => &self.connector_linked,
                        };
                        if starting {
                            linked.store(true, Relaxed);
                        }
                        if linked.load(Relaxed) {
                            ConnectorPhase::Connected
                        } else {
                            ConnectorPhase::Idle
                        }
                    }
                };
                let state = ConnectorStatus {
                    phase,
                    attempt: None,
                };
                if starting {
                    Ok(Reply::ConnectorStarted(ConnectorStarted {
                        state,
                        authorization_url: None,
                    }))
                } else {
                    Ok(Reply::ConnectorStatus(state))
                }
            }
            Call::TelegramSettings(navak_ipc::TelegramSettings::Status) => {
                Ok(Reply::Telegram(Box::new(navak_ipc::TelegramStatus {
                    voice_link: self
                        .telegram_linked
                        .then(|| "settings-voice-fixture".into()),
                    voice: None,
                    enabled: true,
                    has_token: true,
                    running: true,
                    ignored: 0,
                    pairing: if self.telegram_linked {
                        navak_ipc::TelegramPairing::Linked { user_id: 10001 }
                    } else {
                        navak_ipc::TelegramPairing::Candidate {
                            user_id: 10001,
                            name: "Demo".to_owned(),
                            username: None,
                        }
                    },
                    code: None,
                    link: None,
                })))
            }
            Call::GitDiff(query) => Ok(Reply::GitDiff(overview::diff(&query))),
            Call::OutboxList(query) => {
                let page = if self.outward {
                    outward::outbox(&query)
                } else {
                    overview::outbox(&query)
                };
                Ok(Reply::OutboxPage(
                    self.artifact_publications.page(&query, page),
                ))
            }
            Call::OutboxGet(entry)
                if self.artifact_publications.detail(&entry.id).is_some() || self.outward =>
            {
                self.artifact_publications
                    .detail(&entry.id)
                    .or_else(|| outward::outbox_get(&entry.id))
                    .map(|detail| Reply::OutboxDetail(Box::new(detail)))
                    .ok_or_else(|| RpcError::bad_request("no such entry"))
            }
            Call::ReviewsList(query) if self.outward => {
                Ok(Reply::ReviewList(outward::reviews_list(&query)))
            }
            Call::ReviewsGet(run) if self.outward => outward::reviews_get(&run.id)
                .map(|report| Reply::ReviewReport(Box::new(report)))
                .ok_or_else(|| RpcError::bad_request("no such check")),
            Call::ReviewsEstimate(query) if self.outward => {
                Ok(Reply::ReviewEstimate(outward::reviews_estimate(&query)))
            }
            Call::LimitsGet => Ok(Reply::Limits(Box::new(overview::limits()))),
            Call::PreviewConfig(request) => {
                use navak_ipc::{PreviewConfigReply, PreviewEntry, PreviewSource};
                let config = if self.row(&request.session_id)?.title.contains("Ревью") {
                    PreviewConfigReply::Found {
                        source: PreviewSource::NavakToml,
                        entries: vec![PreviewEntry::Server {
                            name: "Web".into(),
                            port: 3000,
                            selection: Some("fixture-preview-selection".into()),
                        }],
                        truncated: false,
                    }
                } else {
                    PreviewConfigReply::Missing
                };
                Ok(Reply::PreviewConfig(Box::new(config)))
            }
            Call::PreviewServer(request) => {
                use navak_ipc::{PreviewServerReply as State, PreviewServerRequest as Action};
                let row = self.row(request.session_id())?;
                let mut projects = self
                    .preview_projects
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let new_target = || {
                    use std::sync::atomic::{AtomicU64, Ordering};
                    static NEXT: AtomicU64 = AtomicU64::new(1);
                    navak_ipc::PreviewRestartTarget {
                        run_id: NEXT.fetch_add(1, Ordering::Relaxed).to_string(),
                        selection: "fixture-preview-selection".into(),
                    }
                };
                let running = |target: &navak_ipc::PreviewRestartTarget| State::Running {
                    port: 3000,
                    restart: Some(target.clone()),
                };
                let state = match request {
                    Action::Start { selection, .. }
                        if selection == "fixture-preview-selection"
                            && row.title.contains("Ревью") =>
                    {
                        running(projects.entry(row.cwd).or_insert_with(new_target))
                    }
                    Action::Start { .. } => {
                        return Err(RpcError::conflict("fixture configuration changed"));
                    }
                    Action::Restart { target, .. } => {
                        let current = projects
                            .get_mut(&row.cwd)
                            .filter(|current| **current == target && row.title.contains("Ревью"))
                            .ok_or_else(|| RpcError::conflict("fixture server changed"))?;
                        *current = new_target();
                        running(current)
                    }
                    Action::Stop { .. } => {
                        projects.remove(&row.cwd);
                        State::Stopped
                    }
                    Action::Status { .. } => projects.get(&row.cwd).map_or(State::Stopped, running),
                };
                Ok(Reply::PreviewServer(state))
            }
            Call::PreviewReview(request)
                if request.selection == "fixture-preview-selection"
                    && self.row(&request.session_id)?.title.contains("Ревью") =>
            {
                Ok(Reply::PreviewReview(navak_ipc::PreviewReviewReply {
                    id: "fixture-preview-review".into(),
                    revision: 0,
                }))
            }
            Call::ArtifactLibrary(request) => {
                artifacts::handle(&self.artifact_bin, &self.first_session(), request)
            }
            Call::ArtifactPublication(request) => self.artifact_publications.handle(
                &self.artifact_bin,
                &self.first_session(),
                request,
            ),
            Call::PreviewView(_) => Ok(Reply::Done),
            Call::Dictate(request) if self.voice_fixture => {
                use navak_ipc::{DictationReply, DictationRequest};
                let reply = match request {
                    DictationRequest::Start { .. } => DictationReply::Recording,
                    DictationRequest::Finish { .. } => DictationReply::Finished {
                        text: "Проверить макет".to_owned(),
                    },
                    DictationRequest::Cancel { .. } => DictationReply::Cancelled,
                };
                Ok(Reply::Dictation(reply))
            }
            Call::Dictate(_) => Ok(Reply::Dictation(navak_ipc::DictationReply::Unavailable {
                reason: navak_ipc::DictationProblem::BackendUnavailable,
            })),
            Call::PreviewPick(request) => {
                Ok(Reply::PreviewPick(navak_ipc::PreviewPickReply::Cancelled {
                    tab: request.tab,
                    ticket: request.ticket,
                }))
            }
            Call::PreviewTabs(_) => Ok(Reply::PreviewTabs(navak_ipc::PreviewTabs {
                active: 1,
                items: vec![1],
                rejected: false,
            })),
            Call::PreviewNavigate(_) => {
                Ok(Reply::PreviewNavigation(navak_ipc::PreviewNavigation {
                    address: Some("/".into()),
                    can_back: false,
                    can_forward: false,
                    rejected: false,
                }))
            }
            Call::SkillsList(_) => Ok(knowledge::skills()),
            Call::SkillsSearch(_) => Ok(knowledge::catalog()),
            Call::NotesList(_) => Ok(knowledge::notes()),
            Call::NotesSearch(query) => Ok(knowledge::hits(&query.query)),
            Call::NotesRead(read) => Ok(knowledge::note(&read.path)),
            Call::InstructionsRead(_) => Ok(knowledge::instructions(r"C:\work\navak\CLAUDE.md")),
            Call::InstructionsWrite(_) => Ok(knowledge::written(r"C:\work\navak\CLAUDE.md")),
            Call::PairingOffer(query) => self.devices.offer(&query.origin),
            Call::PairingList => self.devices.pairing_list(),
            #[cfg(windows)]
            Call::BrowserPair(request)
                if _ctx.desktop_pid().is_some()
                    && std::env::var("NAVAK_TEST_OFFSCREEN").as_deref() == Ok("1")
                    && std::env::var("NAVAK_TEST_DEVICE_PAIRING").as_deref() == Ok("browsers") =>
            {
                self.devices.browser_pair_fixture(request)
            }
            Call::ThemePeer(navak_ipc::ThemePeerRequest::Status) => {
                Ok(screens::theme_peer_status())
            }
            Call::PairingConfirm(grant) => self.devices.decide(&grant.id, Some(&grant)),
            Call::PairingRefuse(pairing) => self.devices.decide(&pairing.id, None),
            Call::DevicesList(query) => self
                .devices
                .list(query.after.as_deref())
                .map(Reply::Devices),
            Call::DevicesRevoke(device) => {
                self.devices.revoke(&device.id).map(Reply::DeviceRevoked)
            }
            Call::ScheduleList => Ok(Reply::ScheduleTasks(screens::schedule_list())),
            Call::ScheduleGet(task) => screens::schedule_get(task.id)
                .map(|detail| Reply::ScheduleTaskDetail(Box::new(detail)))
                .ok_or_else(|| RpcError::bad_request("no such task")),
            Call::ScheduleRuns(query) => Ok(Reply::ScheduleRunPage(screens::schedule_runs(
                query.task_id,
            ))),
            Call::SearchStatus => Ok(Reply::SearchStatus(screens::search_status())),
            Call::SearchQuery(query) => Ok(Reply::SearchResults(screens::search_query(&query))),
            Call::McpImport(import) => panels::import_preview(&import),
            Call::McpCalls(filter) => Ok(self.gateway.calls(filter.server.as_ref(), filter.limit)),
            Call::McpRestart(target) => self.gateway.restart(&self.bus, &target.server).await,
            Call::McpStop(target) => self.gateway.stop(&self.bus, &target.server),
            Call::McpRelease(release) => {
                self.gateway
                    .release(&self.bus, &release.server, &release.client)
            }
            Call::ResourcesSnapshot => Ok(self.gateway.snapshot(&self.data)),
            Call::SessionsSleep(target) => self
                .gateway
                .end_session(&self.bus, &self.data, &target.id, false),
            Call::SessionsKill(target) => self
                .gateway
                .end_session(&self.bus, &self.data, &target.id, true),
            Call::ProvidersList => Ok(self.providers.list()),
            Call::ProvidersTest(target) => Ok(self.providers.test(&target)),
            Call::ProvidersSave(save) => Ok(self.providers.save(&save)),
            Call::ProvidersDelete(delete) => self.providers.delete(&delete.id, delete.confirm),
            Call::ProvidersSetDefault(target) => Ok(self.providers.set_default(&target.id)),
            Call::RulesList if self.rules.is_some() => {
                Ok(self.rules.as_ref().map_or(Reply::Done, rules::Rules::list))
            }
            Call::RulesTest(call) if self.rules.is_some() => Ok(self
                .rules
                .as_ref()
                .map_or(Reply::Done, |rules| rules.test(&call))),
            Call::RulesSave(save) if self.rules.is_some() => match &self.rules {
                Some(rules) => rules.save(&save.text),
                None => Ok(Reply::Done),
            },
            Call::RulesDelete(delete) if self.rules.is_some() => Ok(self
                .rules
                .as_ref()
                .map_or(Reply::Done, |rules| rules.delete(&delete.id))),
            Call::RepliesList(_) => Ok(Reply::Replies(tails::replies(&self.first_session()))),
            Call::RepliesGet(_) | Call::RepliesAdvance(_) | Call::RepliesStart(_) => {
                let first = tails::replies(&self.first_session()).into_iter().next();
                first
                    .map(|view| Reply::ReplyView(Box::new(view)))
                    .ok_or_else(|| RpcError::bad_request("no reply"))
            }
            Call::GhPrView(_) => Ok(Reply::GhPr(Box::new(tails::pr()))),
            Call::CompatStatus => Ok(Reply::CompatStatus(Box::new(tails::compat()))),
            other => match &self.queues {
                Some(queues) => self.queue_call(queues, other),
                // Without `--queue` nothing ever waits: the queue is empty,
                // not unreadable, so the window shows no error over the field.
                None if matches!(other, Call::QueueList(_)) => match other {
                    Call::QueueList(query) if query.open_only.is_some() => {
                        Ok(Reply::QueueList(navak_ipc::QueueList {
                            items: Vec::new(),
                            truncated: false,
                        }))
                    }
                    _ => Ok(Reply::QueueItems(Vec::new())),
                },
                None => Err(RpcError::bad_request(format!(
                    "the fake engine does not implement {}",
                    other.method()
                ))),
            },
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = parse()?;
    // The window's checks that answer requests run only against this name.
    let mut config = ServerConfig::new(navak_app::engine::STAND_IN_ENGINE);
    config.pipe_name = options.pipe.clone();
    #[cfg(windows)]
    if std::env::var("NAVAK_TEST_OFFSCREEN").as_deref() == Ok("1")
        && std::env::var("NAVAK_TEST_SETTINGS").as_deref() == Ok("devices")
    {
        // The screenshot fixture lives in <install>/examples alongside the tested app.
        // Use the same desktop identity check as the engine for the pairing IPC methods.
        let exe = std::env::current_exe()?;
        let install = exe
            .parent()
            .filter(|dir| dir.file_name().is_some_and(|name| name == "examples"))
            .and_then(std::path::Path::parent)
            .filter(|dir| dir.join("navak-app.exe").is_file())
            .ok_or("device fixture needs <install>/examples and the installed window")?;
        let dirs = navak_win::pipe_peer::InstallDirs::new([install.to_owned()]);
        config.roles = Some(Arc::new(navak_ipc::roles::JobRoles::new(dirs)));
    }
    let bus = EventBus::new();
    let mask_answer = if let Some(count) = options.mask_values {
        let fixture = mask_frame::Fixture::new(count);
        bus.publish(&Event::SecretsFingerprints(Box::new(
            navak_ipc::KnownFingerprints {
                feed_rules: false,
                fingerprints: navak_ipc::FingerprintData(serde_json::to_value(fixture.prints)?),
            },
        )));
        Some(fixture.answer)
    } else {
        None
    };
    let mut data = generate(&options);
    // The session whose turn runs with messages waiting behind it.
    let seeded = (options.queue_seed > 0)
        .then(|| {
            data.summaries
                .iter_mut()
                .find(|summary| summary.title == TITLES[1])
                .map(|summary| {
                    summary.state = SessionState::Active;
                    summary.attention = None;
                    summary.id.clone()
                })
        })
        .flatten();
    if options.queue && seeded.is_none() {
        // Every session idle, so the first message starts a turn.
        for summary in &mut data.summaries {
            summary.state = SessionState::Idle;
            summary.attention = None;
        }
    }
    let requests = requests::Requests::new(bus.clone());
    if options.requests || options.big_input {
        // The two newest waiting sessions, newest first, as the list sorts.
        let mut waiting: Vec<usize> = (0..data.summaries.len())
            .filter(|&i| data.summaries[i].attention.is_some())
            .collect();
        waiting.truncate(2);
        if let [a, b] = waiting[..] {
            let mut pair = [data.summaries[a].clone(), data.summaries[b].clone()];
            requests.start(&mut pair, options.big_input);
            let [first, second] = pair;
            data.summaries[a] = first;
            data.summaries[b] = second;
        } else {
            return Err("--requests 1 needs two waiting sessions (--waiting 2 or more)".into());
        }
    }
    let mut providers = providers::Providers::new(
        options.codex_missing,
        options.providers_ok,
        options.acp_agent,
    );
    if options.telegram_linked {
        providers.add_voice_fixture();
    }
    let fake = Arc::new(Fake {
        devices: screens::Devices::default(),
        artifact_bin: Mutex::default(),
        artifact_publications: artifacts::Publications::default(),
        data: Arc::new(Mutex::new(data)),
        requests,
        bus: bus.clone(),
        feeds: feed::Feeds::new(options.feed_rows, options.feed_code, options.feed_media)
            .with_mask_answer(mask_answer)
            .with_tasks(options.tasks),
        tasks: options.tasks,
        feed_fail: options.feed_fail,
        send_fail: options.send_fail,
        sent: std::sync::atomic::AtomicI64::new(0),
        old_engine: options.old_engine,
        lose_answers: std::sync::atomic::AtomicU64::new(options.lose_answers),
        restart: tokio::sync::Notify::new(),
        by_id: Mutex::new(std::collections::HashMap::new()),
        preview_projects: Mutex::default(),
        extra_commands: options.commands,
        attachments: Mutex::new(std::collections::HashMap::new()),
        attach_limit: options.attach_limit,
        queues: options.queue.then(queue::Queues::default),
        switches: switches::Switches::default(),
        codex_missing: options.codex_missing,
        outward: options.outward,
        voice_fixture: options.voice_fixture,
        no_cli: options.no_cli,
        rules: options.rules.then(rules::Rules::default),
        providers,
        telegram_linked: options.telegram_linked,
        acp: providers::AcpAgents::new(options.acp_agent),
        gateway: panels::Gateway::new(Duration::from_millis(options.mcp_restart_ms)),
        connector_linked: std::sync::atomic::AtomicBool::new(false),
        slack_configured: std::sync::atomic::AtomicBool::new(false),
        slack_linked: std::sync::atomic::AtomicBool::new(false),
        spool: if options.feed_media && options.image_file {
            // Where the real engine keeps them, from the same environment
            // (`NAVAK_HOME`) the window resolves its picture stores from.
            // Without `NAVAK_HOME` that would be the user's own profile: the
            // stand-in writes nothing there, and says so instead of serving
            // files no window of a test reads.
            if std::env::var_os(navak_core::paths::HOME_OVERRIDE_ENV).is_none_or(|v| v.is_empty()) {
                return Err("--image-file 1 needs NAVAK_HOME, the same the window gets".into());
            }
            let paths = navak_core::paths::Paths::from_env()?;
            Some(media::Spool::create(paths.data_dir())?)
        } else {
            None
        },
    });
    if let (Some(session), Some(queues)) = (&seeded, &fake.queues) {
        let texts = queue::SEED_TEXTS;
        queues.seed(session, &texts[..options.queue_seed.min(texts.len())]);
    }
    if options.feed_media {
        // Made once before serving, so no answer waits for it.
        println!(
            "photo bytes={} as_file={}",
            media::big_bytes(),
            fake.spool.is_some()
        );
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    // Connections that lose an answer go within this; the rest drain.
    config.shutdown_grace = Duration::from_millis(200);
    runtime.block_on(async move {
        let server = Server::bind(config.clone(), bus.clone())?;
        println!(
            "fake engine listening on {} with {} sessions",
            options.pipe, options.sessions
        );
        // Report connected clients, so a measurement can confirm the window
        // really is connected.
        let watched = bus.clone();
        tokio::spawn(async move {
            let mut last = usize::MAX;
            loop {
                let now = watched.connection_count();
                if now != last {
                    println!("connections={now}");
                    last = now;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        if let Some(every) = options.churn {
            let fake = Arc::clone(&fake);
            let bus = bus.clone();
            let mut rng = fastrand::Rng::with_seed(options.seed + 1);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(every).await;
                    if let Some(event) = fake.churn(&mut rng) {
                        bus.publish(&event);
                    }
                }
            });
        }
        if let Some(micros) = 1_000_000u64.checked_div(options.stream_hz) {
            let fake = Arc::clone(&fake);
            let bus = bus.clone();
            let every = Duration::from_micros(micros);
            let targets = options.stream_targets;
            tokio::spawn(async move {
                // A stream of its own per session, so each feed sees whole
                // turns; the sessions take turns, one event a tick.
                let mut streams: std::collections::HashMap<SessionId, feed::Stream> =
                    std::collections::HashMap::new();
                let mut turn = 0usize;
                let mut tick = tokio::time::interval(every);
                loop {
                    tick.tick().await;
                    let open = fake.feeds.targets(targets);
                    let Some(target) = open.get(turn % open.len().max(1)).cloned() else {
                        continue;
                    };
                    turn = turn.wrapping_add(1);
                    let event = streams
                        .entry(target.clone())
                        .or_insert_with(feed::Stream::new)
                        .next_event();
                    fake.feeds.record(&target, &event);
                    bus.publish(&Event::SessionEvent {
                        session_id: target,
                        event,
                        seq: None,
                        at: None,
                    });
                }
            });
        }
        let mut server = server;
        loop {
            let restart = fake.restart.notified();
            server.serve(Arc::clone(&fake), restart).await?;
            println!("restarted: connections dropped");
            // The pipe of the old server may take a moment to go.
            let mut tries = 0;
            server = loop {
                match Server::bind(config.clone(), bus.clone()) {
                    Ok(server) => break server,
                    Err(error) if tries < 50 => {
                        tries += 1;
                        let _ = error;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(error) => return Err(error.into()),
                }
            };
        }
    })
}

//! One fixed set of stand-in data for every main-screen variant, so the
//! pictures differ only in how they look. Plain structures with static
//! text: nothing is read from disk, the engine or the network.

/// Which CLI runs a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Agent {
    ClaudeCode,
    Codex,
}

impl Agent {
    /// The product name as the CLI calls itself.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

/// Where a session stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionState {
    /// Waits for the user: a question or a permission request.
    Waiting,
    /// A turn is running.
    Working,
    /// A message waits for its turn to start.
    Queued,
    /// The last turn ended with an error.
    Failed,
    /// Nothing runs; the process is asleep.
    Idle,
}

impl SessionState {
    /// A short Russian label, for variants that print the state as text.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Waiting => "ждёт ответа",
            Self::Working => "работает",
            Self::Queued => "в очереди",
            Self::Failed => "ошибка",
            Self::Idle => "спит",
        }
    }
}

/// A project (a folder with a repository).
#[derive(Clone, Debug)]
pub(crate) struct Project {
    pub(crate) name: &'static str,
    pub(crate) path: &'static str,
    pub(crate) branch: &'static str,
}

/// One row of the session list.
#[derive(Clone, Debug)]
pub(crate) struct Session {
    pub(crate) title: &'static str,
    pub(crate) agent: Agent,
    /// Index into [`Workspace::projects`].
    pub(crate) project: usize,
    pub(crate) state: SessionState,
    /// The last line of the agent's answer or of its current work.
    pub(crate) last_line: &'static str,
    /// When it last changed, as the list shows it.
    pub(crate) time: &'static str,
    pub(crate) pinned: bool,
    /// Messages the user has not seen yet.
    pub(crate) unread: u32,
}

/// A run of text inside a paragraph or a list item.
#[derive(Clone, Debug)]
pub(crate) enum Inline {
    Text(&'static str),
    /// Inline code, shown in the mono face.
    Code(&'static str),
}

/// One block of an agent's answer.
#[derive(Clone, Debug)]
pub(crate) enum Block {
    Heading(&'static str),
    Paragraph(Vec<Inline>),
    /// Bulleted list; each item is a line of inlines.
    List(Vec<Vec<Inline>>),
    Code {
        language: &'static str,
        code: &'static str,
    },
}

/// What kind of work a tool call did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolKind {
    Read,
    Edit,
    Command,
    Search,
    Subagent,
}

/// One tool call in the feed.
#[derive(Clone, Debug)]
pub(crate) struct ToolCall {
    pub(crate) kind: ToolKind,
    /// The verb, as a card header shows it ("Прочитан файл").
    pub(crate) verb: &'static str,
    /// What it worked on: a path, a command line, a query, a task.
    pub(crate) target: &'static str,
    /// Lines added and removed, for edits.
    pub(crate) added: u32,
    pub(crate) removed: u32,
    /// Exit code, for commands.
    pub(crate) exit_code: Option<i32>,
    pub(crate) failed: bool,
    /// A short output or summary line, if the card shows one.
    pub(crate) output: Option<&'static str>,
    /// How long it took, as shown.
    pub(crate) duration: &'static str,
}

/// A permission request that waits for the user.
#[derive(Clone, Debug)]
pub(crate) struct PermissionRequest {
    pub(crate) question: &'static str,
    /// The exact command or action being asked about.
    pub(crate) detail: &'static str,
    /// The answers offered, first one is the safe default.
    pub(crate) options: Vec<&'static str>,
}

/// One entry of the open session's feed, top to bottom.
#[derive(Clone, Debug)]
pub(crate) enum FeedItem {
    User {
        text: &'static str,
        time: &'static str,
    },
    /// The folded summary of a finished turn.
    TurnSummary {
        text: &'static str,
        thoughts: u32,
        commands: u32,
        errors: u32,
        duration: &'static str,
    },
    Answer(Vec<Block>),
    Tool(ToolCall),
    Permission(PermissionRequest),
    /// An answer still being written.
    Streaming(&'static str),
}

/// The session shown in the feed.
#[derive(Clone, Debug)]
pub(crate) struct OpenSession {
    /// Index into [`Workspace::sessions`].
    pub(crate) session: usize,
    pub(crate) feed: Vec<FeedItem>,
}

/// A message queued behind the running turn.
#[derive(Clone, Debug)]
pub(crate) struct QueuedMessage {
    pub(crate) text: &'static str,
}

/// The settings of the next turn, as the line under the message field shows
/// them.
#[derive(Clone, Debug)]
pub(crate) struct TurnSettings {
    pub(crate) agent: Agent,
    pub(crate) model: &'static str,
    pub(crate) reasoning: &'static str,
    pub(crate) mode: &'static str,
    pub(crate) mcp_profile: &'static str,
    pub(crate) computer: &'static str,
    pub(crate) project: &'static str,
    pub(crate) branch: &'static str,
}

/// One usage window of the subscription.
#[derive(Clone, Debug)]
pub(crate) struct Limit {
    pub(crate) label: &'static str,
    pub(crate) used_percent: u8,
    pub(crate) resets_in: &'static str,
}

/// One MCP server.
#[derive(Clone, Debug)]
pub(crate) struct McpServer {
    pub(crate) name: &'static str,
    pub(crate) up: bool,
    pub(crate) tools: u32,
    pub(crate) error: Option<&'static str>,
}

/// An outward action held for approval.
#[derive(Clone, Debug)]
pub(crate) struct OutboxItem {
    pub(crate) kind: &'static str,
    pub(crate) summary: &'static str,
}

/// One category of the context window.
#[derive(Clone, Debug)]
pub(crate) struct ContextShare {
    pub(crate) category: &'static str,
    pub(crate) percent: u8,
}

/// The context window of the open session.
#[derive(Clone, Debug)]
pub(crate) struct Context {
    pub(crate) used_tokens: &'static str,
    pub(crate) window_tokens: &'static str,
    /// Used share of the whole window.
    pub(crate) used_percent: u8,
    /// Shares of the used part, adding up to 100.
    pub(crate) shares: Vec<ContextShare>,
}

/// A file the open session changed.
#[derive(Clone, Debug)]
pub(crate) struct ChangedFile {
    pub(crate) path: &'static str,
    pub(crate) added: u32,
    pub(crate) removed: u32,
}

/// Everything a main screen shows.
#[derive(Clone, Debug)]
pub(crate) struct Workspace {
    pub(crate) projects: Vec<Project>,
    pub(crate) sessions: Vec<Session>,
    pub(crate) open: OpenSession,
    pub(crate) queue: Vec<QueuedMessage>,
    pub(crate) turn: TurnSettings,
    pub(crate) limits: Vec<Limit>,
    pub(crate) mcp: Vec<McpServer>,
    pub(crate) outbox: Vec<OutboxItem>,
    pub(crate) context: Context,
    pub(crate) changed_files: Vec<ChangedFile>,
}

impl Workspace {
    /// The session shown in the feed.
    pub(crate) fn open_session(&self) -> &Session {
        &self.sessions[self.open.session]
    }

    /// The project of `session`.
    pub(crate) fn project_of(&self, session: &Session) -> &Project {
        &self.projects[session.project]
    }

    /// MCP servers that are up.
    pub(crate) fn mcp_up(&self) -> usize {
        self.mcp.iter().filter(|server| server.up).count()
    }

    /// Sessions in `state`.
    pub(crate) fn count(&self, state: SessionState) -> usize {
        self.sessions.iter().filter(|s| s.state == state).count()
    }
}

const RUST_SNIPPET: &str = "\
pub async fn send_with_retry(client: &Client, req: Request) -> Result<Response, SendError> {
    let mut delay = Duration::from_millis(200);
    for attempt in 1..=MAX_ATTEMPTS {
        match client.execute(req.try_clone().ok_or(SendError::NotCloneable)?).await {
            Ok(resp) if !resp.status().is_server_error() => return Ok(resp),
            Ok(_) | Err(_) if attempt < MAX_ATTEMPTS => sleep(delay).await,
            other => return other.map_err(SendError::from),
        }
        delay = (delay * 2).min(Duration::from_secs(5));
    }
    Err(SendError::Exhausted)
}";

fn session(
    title: &'static str,
    agent: Agent,
    project: usize,
    state: SessionState,
    last_line: &'static str,
    time: &'static str,
) -> Session {
    Session {
        title,
        agent,
        project,
        state,
        last_line,
        time,
        pinned: false,
        unread: 0,
    }
}

/// The one data set every variant shows.
pub(crate) fn sample() -> Workspace {
    use Agent::{ClaudeCode, Codex};
    use SessionState::{Failed, Idle, Queued, Waiting, Working};

    let projects = vec![
        Project {
            name: "orbita-api",
            path: "C:\\Work\\orbita-api",
            branch: "fix/retry-backoff",
        },
        Project {
            name: "lumen-web",
            path: "C:\\Work\\lumen-web",
            branch: "main",
        },
        Project {
            name: "tarif-calc",
            path: "C:\\Work\\tarif-calc",
            branch: "feat/vat-rates",
        },
        Project {
            name: "dock-scripts",
            path: "C:\\Work\\dock-scripts",
            branch: "main",
        },
        Project {
            name: "kassa-bot",
            path: "C:\\Work\\kassa-bot",
            branch: "main",
        },
        Project {
            name: "infra",
            path: "C:\\Work\\infra",
            branch: "main",
        },
    ];

    let sessions = vec![
        Session {
            pinned: true,
            unread: 1,
            ..session(
                "Повторы запросов к платёжному шлюзу",
                ClaudeCode,
                0,
                Waiting,
                "Разрешить git push в origin/main?",
                "сейчас",
            )
        },
        Session {
            unread: 2,
            ..session(
                "Миграция таблицы заказов",
                Codex,
                0,
                Waiting,
                "Какой тип оставить для суммы: numeric или bigint?",
                "4 мин",
            )
        },
        Session {
            pinned: true,
            ..session(
                "Тёмная тема на странице тарифов",
                ClaudeCode,
                1,
                Working,
                "Правлю переменные цвета в tokens.css…",
                "1 мин",
            )
        },
        session(
            "Тесты расчёта НДС",
            Codex,
            2,
            Working,
            "cargo test vat:: — 14 из 31",
            "2 мин",
        ),
        session(
            "Обновить README к выпуску 2.3",
            ClaudeCode,
            1,
            Queued,
            "В очереди за «Тёмная тема на странице тарифов»",
            "6 мин",
        ),
        session(
            "Сборка образа для стенда",
            ClaudeCode,
            3,
            Failed,
            "docker build: не найден файл .env.stage",
            "12 мин",
        ),
        Session {
            pinned: true,
            ..session(
                "Еженедельный отчёт по ошибкам",
                Codex,
                3,
                Idle,
                "Отчёт сохранён в reports/2026-49.md",
                "вчера",
            )
        },
        session(
            "Кэш справочника валют",
            ClaudeCode,
            0,
            Idle,
            "Готово: кэш живёт 15 минут, тест добавлен",
            "38 мин",
        ),
        session(
            "Форма обратной связи",
            ClaudeCode,
            1,
            Idle,
            "Валидация телефона перенесена на сервер",
            "1 ч",
        ),
        session(
            "Округление копеек",
            Codex,
            2,
            Idle,
            "Используем банковское округление, как в ТЗ",
            "2 ч",
        ),
        session(
            "Разбор медленного запроса",
            ClaudeCode,
            0,
            Idle,
            "Добавил индекс по (client_id, created_at)",
            "3 ч",
        ),
        session(
            "Скрипт резервных копий",
            Codex,
            3,
            Idle,
            "Ротация: хранить 7 дневных и 4 недельных",
            "вчера",
        ),
        session(
            "Адаптив меню на телефоне",
            ClaudeCode,
            1,
            Idle,
            "Меню складывается после 640 px",
            "пн",
        ),
        // Older sessions, as a project's folder in the list shows them.
        session(
            "Логи запросов в JSON",
            ClaudeCode,
            0,
            Idle,
            "Поля trace_id и client_id в каждой строке",
            "вчера",
        ),
        session(
            "Таймауты клиента базы",
            Codex,
            0,
            Idle,
            "statement_timeout 5 с для фоновых задач",
            "пн",
        ),
        session(
            "Ротация ключей API",
            ClaudeCode,
            0,
            Idle,
            "Старый ключ живёт ещё сутки после выпуска нового",
            "3 дек",
        ),
        session(
            "Проверка живости для балансировщика",
            ClaudeCode,
            0,
            Idle,
            "/healthz отвечает за 2 мс, база не трогается",
            "28 нояб",
        ),
        session(
            "Постраничный вывод в /orders",
            Codex,
            0,
            Idle,
            "Курсор вместо offset, тесты на границы",
            "25 нояб",
        ),
        session(
            "Ленивая загрузка картинок",
            ClaudeCode,
            1,
            Idle,
            "loading=lazy и размеры у всех img",
            "вт",
        ),
        session(
            "Шрифты без мигания",
            ClaudeCode,
            1,
            Idle,
            "font-display: optional, предзагрузка двух начертаний",
            "30 нояб",
        ),
        session(
            "Таблица ставок по регионам",
            Codex,
            2,
            Idle,
            "85 регионов, источник указан в комментарии",
            "вчера",
        ),
        session(
            "Ответы на частые вопросы",
            ClaudeCode,
            4,
            Idle,
            "12 ответов, тон согласован",
            "2 дек",
        ),
        session(
            "Вебхук Telegram",
            Codex,
            4,
            Idle,
            "Подпись запроса проверяется, повтор отклоняется",
            "1 дек",
        ),
        session(
            "Тексты кнопок",
            ClaudeCode,
            4,
            Idle,
            "Кнопки короче 20 знаков",
            "28 нояб",
        ),
        session(
            "Обновить Caddy до 2.9",
            ClaudeCode,
            5,
            Idle,
            "Конфиг проверен caddy validate",
            "26 нояб",
        ),
        session(
            "Резервные копии базы в S3",
            Codex,
            5,
            Idle,
            "Ежедневно в 03:00, хранить 30 дней",
            "20 нояб",
        ),
        session(
            "Импорт тарифов из Excel",
            Codex,
            2,
            Idle,
            "Пропущены 3 строки без кода региона",
            "пн",
        ),
    ];

    let feed = vec![
        FeedItem::User {
            text: "Шлюз иногда отвечает 502, и заказ падает целиком. Сделай повтор запроса \
                   с паузой, но без бесконечного цикла, и покрой тестом.",
            time: "14:02",
        },
        FeedItem::TurnSummary {
            text: "думал 2 раза · 3 команды · 1 ошибка",
            thoughts: 2,
            commands: 3,
            errors: 1,
            duration: "1 мин 48 с",
        },
        FeedItem::Answer(vec![
            Block::Heading("Повтор с нарастающей паузой"),
            Block::Paragraph(vec![
                Inline::Text("Ошибка была в том, что "),
                Inline::Code("send_order"),
                Inline::Text(" отдавал первый же ответ 5xx наверх. Теперь запрос уходит через "),
                Inline::Code("send_with_retry"),
                Inline::Text(":"),
            ]),
            Block::List(vec![
                vec![
                    Inline::Text("не больше "),
                    Inline::Code("MAX_ATTEMPTS = 4"),
                    Inline::Text(" попыток;"),
                ],
                vec![Inline::Text(
                    "пауза растёт вдвое, от 200 мс до потолка в 5 с;",
                )],
                vec![
                    Inline::Text("ответы 4xx не повторяются, ошибка сразу уходит в "),
                    Inline::Code("SendError"),
                    Inline::Text("."),
                ],
            ]),
            Block::Code {
                language: "rust",
                code: RUST_SNIPPET,
            },
        ]),
        FeedItem::Tool(ToolCall {
            kind: ToolKind::Read,
            verb: "Прочитан файл",
            target: "src/gateway/client.rs",
            added: 0,
            removed: 0,
            exit_code: None,
            failed: false,
            output: Some("214 строк"),
            duration: "0,1 с",
        }),
        FeedItem::Tool(ToolCall {
            kind: ToolKind::Edit,
            verb: "Изменён файл",
            target: "src/gateway/retry.rs",
            added: 12,
            removed: 3,
            exit_code: None,
            failed: false,
            output: None,
            duration: "0,2 с",
        }),
        FeedItem::Tool(ToolCall {
            kind: ToolKind::Command,
            verb: "Команда",
            target: "cargo test gateway::retry",
            added: 0,
            removed: 0,
            exit_code: Some(1),
            failed: true,
            output: Some(
                "test gateway::retry::gives_up_after_max_attempts ... FAILED\n\
                 assertion failed: attempts == 4 (left: 5)",
            ),
            duration: "8,4 с",
        }),
        FeedItem::Tool(ToolCall {
            kind: ToolKind::Search,
            verb: "Поиск",
            target: "\"MAX_ATTEMPTS\" в src/",
            added: 0,
            removed: 0,
            exit_code: None,
            failed: false,
            output: Some("3 совпадения в 2 файлах"),
            duration: "0,3 с",
        }),
        FeedItem::Tool(ToolCall {
            kind: ToolKind::Subagent,
            verb: "Субагент",
            target: "Проверить, где ещё вызывается send_order без повтора",
            added: 0,
            removed: 0,
            exit_code: None,
            failed: false,
            output: Some("Нашёл 2 места: webhook.rs и refund.rs, оба переведены"),
            duration: "42 с",
        }),
        FeedItem::Permission(PermissionRequest {
            question: "Разрешить git push в origin/main?",
            detail: "git push origin fix/retry-backoff:main",
            options: vec![
                "Отклонить",
                "Разрешить один раз",
                "Разрешить для этой сессии",
            ],
        }),
        FeedItem::User {
            text: "Подожди с push. Сначала покажи, что тесты зелёные.",
            time: "14:06",
        },
        FeedItem::Streaming("Запускаю cargo test целиком, после этого пришлю итог по каждому"),
    ];

    Workspace {
        projects,
        sessions,
        open: OpenSession { session: 0, feed },
        queue: vec![
            QueuedMessage {
                text: "После тестов обнови CHANGELOG одной строкой",
            },
            QueuedMessage {
                text: "И открой черновик PR в ветку main",
            },
        ],
        turn: TurnSettings {
            agent: ClaudeCode,
            model: "Opus",
            reasoning: "высокий",
            mode: "спрашивать перед правкой",
            mcp_profile: "Разработка",
            computer: "Этот компьютер",
            project: "orbita-api",
            branch: "fix/retry-backoff",
        },
        limits: vec![
            Limit {
                label: "5 часов",
                used_percent: 62,
                resets_in: "1 ч 40 мин",
            },
            Limit {
                label: "Неделя",
                used_percent: 38,
                resets_in: "4 дн",
            },
        ],
        mcp: vec![
            McpServer {
                name: "github",
                up: true,
                tools: 26,
                error: None,
            },
            McpServer {
                name: "postgres",
                up: true,
                tools: 4,
                error: None,
            },
            McpServer {
                name: "context7",
                up: true,
                tools: 2,
                error: None,
            },
            McpServer {
                name: "playwright",
                up: true,
                tools: 21,
                error: None,
            },
            McpServer {
                name: "filesystem",
                up: true,
                tools: 11,
                error: None,
            },
            McpServer {
                name: "sentry",
                up: false,
                tools: 0,
                error: Some("не отвечает 30 с, перезапуск через 1 мин"),
            },
        ],
        outbox: vec![
            OutboxItem {
                kind: "git push",
                summary: "fix/retry-backoff → origin/main, 3 коммита",
            },
            OutboxItem {
                kind: "Комментарий в PR",
                summary: "github: «Повтор запросов готов, прошу посмотреть»",
            },
        ],
        context: Context {
            used_tokens: "84 тыс.",
            window_tokens: "200 тыс.",
            used_percent: 42,
            shares: vec![
                ContextShare {
                    category: "Системные инструкции",
                    percent: 9,
                },
                ContextShare {
                    category: "Инструменты MCP",
                    percent: 14,
                },
                ContextShare {
                    category: "Файлы проекта",
                    percent: 31,
                },
                ContextShare {
                    category: "Разговор",
                    percent: 38,
                },
                ContextShare {
                    category: "Вывод команд",
                    percent: 8,
                },
            ],
        },
        changed_files: vec![
            ChangedFile {
                path: "src/gateway/retry.rs",
                added: 12,
                removed: 3,
            },
            ChangedFile {
                path: "src/gateway/client.rs",
                added: 4,
                removed: 9,
            },
            ChangedFile {
                path: "src/orders/webhook.rs",
                added: 2,
                removed: 1,
            },
            ChangedFile {
                path: "tests/retry.rs",
                added: 38,
                removed: 0,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sample_has_the_promised_shape() {
        let ws = sample();
        assert_eq!(ws.projects.len(), 6);
        assert_eq!(ws.sessions.len(), 27);
        assert_eq!(ws.count(SessionState::Waiting), 2);
        assert_eq!(ws.count(SessionState::Working), 2);
        assert_eq!(ws.count(SessionState::Queued), 1);
        assert_eq!(ws.count(SessionState::Failed), 1);
        assert_eq!(ws.count(SessionState::Idle), 21);
        assert_eq!((ws.mcp_up(), ws.mcp.len()), (5, 6));
        assert_eq!(ws.outbox.len(), 2);
        assert_eq!(ws.queue.len(), 2);
        assert_eq!(ws.changed_files.len(), 4);
        let shares: u32 = ws.context.shares.iter().map(|s| u32::from(s.percent)).sum();
        assert_eq!(shares, 100);
        let tools = ws
            .open
            .feed
            .iter()
            .filter(|item| matches!(item, FeedItem::Tool(_)))
            .count();
        assert_eq!(tools, 5);
        assert!(ws.sessions.iter().all(|s| s.project < ws.projects.len()));
    }
}

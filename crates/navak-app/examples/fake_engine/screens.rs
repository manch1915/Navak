//! Answers for the screens beside the feed that read the engine once: the
//! scheduled tasks (`schedule.list`, `schedule.get`, `schedule.runs`) and the
//! history search (`search.status`, `search.query`). Fixed data, enough for
//! every state of a row to show: on, off, running, failed, no schedule; hits
//! of every role with marks.

use navak_core::model::{AgentKind, SessionId};
use navak_core::schedule::{RunReason, RunStatus, ScheduleRun, ScheduledTask};
use navak_ipc::{
    ScheduleRunPage, ScheduleTaskDetail, ScheduleTaskList, ScheduleTaskView, ScheduleWhen,
    SearchHighlight, SearchHit, SearchQuery, SearchResults, SearchRole, SearchStatus,
};

use super::now_ms;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

struct Seed {
    name: &'static str,
    prompt: &'static str,
    cron: Option<&'static str>,
    ru: &'static str,
    en: &'static str,
    cwd: &'static str,
    agent: AgentKind,
    enabled: bool,
    running: bool,
    problem: Option<&'static str>,
    last: Option<RunStatus>,
}

const SEEDS: [Seed; 6] = [
    Seed {
        name: "Утренний обзор входящих",
        prompt: "Разбери входящие и составь список того, что ждёт ответа",
        cron: Some("0 9 * * 1-5"),
        ru: "каждый будний день в 09:00",
        en: "every weekday at 09:00",
        cwd: r"C:\Projects\inbox",
        agent: AgentKind::Claude,
        enabled: true,
        running: false,
        problem: None,
        last: Some(RunStatus::Done),
    },
    Seed {
        name: "Ночная проверка зависимостей",
        prompt: "cargo deny check и отчёт в docs/DEBT.md",
        cron: Some("30 2 * * *"),
        ru: "каждый день в 02:30",
        en: "every day at 02:30",
        cwd: r"C:\Projects\navak",
        agent: AgentKind::Codex,
        enabled: true,
        running: true,
        problem: None,
        last: Some(RunStatus::Failed),
    },
    Seed {
        name: "Отчёт по часам для трекера за неделю с разбивкой по проектам и клиентам",
        prompt: "Собери часы за неделю",
        cron: Some("0 18 * * 5"),
        ru: "по пятницам в 18:00",
        en: "on Fridays at 18:00",
        cwd: r"C:\Projects\очень-длинное-имя-проекта-для-проверки\вложенная-папка",
        agent: AgentKind::Claude,
        enabled: false,
        running: false,
        problem: None,
        last: Some(RunStatus::Skipped),
    },
    Seed {
        name: "Резервная копия заметок",
        prompt: "Сделай копию заметок",
        cron: Some("0 */6 * * *"),
        ru: "каждые 6 часов",
        en: "every 6 hours",
        cwd: r"C:\Projects\notes",
        agent: AgentKind::Claude,
        enabled: true,
        running: false,
        problem: Some("папка не найдена"),
        last: Some(RunStatus::Failed),
    },
    Seed {
        name: "Разовый прогон тестов",
        prompt: "just check",
        cron: None,
        ru: "",
        en: "",
        cwd: r"C:\Projects\atlas-web",
        agent: AgentKind::Claude,
        enabled: true,
        running: false,
        problem: None,
        last: None,
    },
    Seed {
        name: "Сводка лимитов",
        prompt: "Сколько осталось лимитов",
        cron: Some("0 12 * * *"),
        ru: "каждый день в 12:00",
        en: "every day at 12:00",
        cwd: r"C:\Projects\navak",
        agent: AgentKind::Claude,
        enabled: true,
        running: false,
        problem: None,
        last: Some(RunStatus::Done),
    },
];

fn run(task_id: i64, n: i64, status: RunStatus, ago: i64) -> ScheduleRun {
    let slot = now_ms() - ago;
    ScheduleRun {
        id: task_id * 100 + n,
        task_id,
        slot,
        last_slot: None,
        slot_count: 1,
        status,
        reason: match status {
            RunStatus::Failed => RunReason::TurnFailed,
            RunStatus::Skipped => RunReason::Missed,
            _ => RunReason::OnTime,
        },
        started_at: Some(slot + 2_000),
        finished_at: (status != RunStatus::Running).then_some(slot + 4 * MINUTE),
        session_id: (status != RunStatus::Skipped)
            .then(|| SessionId(format!("sched-{task_id}-{n}"))),
    }
}

fn view(id: i64, seed: &Seed) -> ScheduleTaskView {
    let now = now_ms();
    ScheduleTaskView {
        task: ScheduledTask {
            id,
            name: seed.name.to_owned(),
            description: None,
            prompt: seed.prompt.to_owned(),
            cron: seed.cron.map(str::to_owned),
            time_zone: "Asia/Yerevan".to_owned(),
            cwd: Some(seed.cwd.to_owned()),
            agent: seed.agent,
            model: None,
            permission_mode: None,
            enabled: seed.enabled,
            max_run_secs: Some(1_800),
            max_turns: None,
            catch_up_days: 1,
            import_key: None,
            created_at: now - 30 * 24 * HOUR,
            updated_at: now - 2 * 24 * HOUR,
            provider: None,
        },
        when: seed.cron.map(|_| ScheduleWhen {
            ru: seed.ru.to_owned(),
            en: seed.en.to_owned(),
        }),
        next_run_at: (seed.enabled && seed.cron.is_some()).then_some(now + 3 * HOUR + 12 * MINUTE),
        running: seed.running,
        problem: seed.problem.map(str::to_owned),
        last_run: seed
            .last
            .map(|status| run(id, 1, status, 5 * HOUR + id * 7 * MINUTE)),
    }
}

/// `schedule.list`.
pub(crate) fn schedule_list() -> ScheduleTaskList {
    ScheduleTaskList {
        tasks: SEEDS
            .iter()
            .enumerate()
            .map(|(at, seed)| view(at as i64 + 1, seed))
            .collect(),
        scheduler_enabled: true,
    }
}

fn runs_of(id: i64) -> Vec<ScheduleRun> {
    let statuses = [
        RunStatus::Done,
        RunStatus::Failed,
        RunStatus::Done,
        RunStatus::Skipped,
        RunStatus::Done,
        RunStatus::Interrupted,
        RunStatus::Done,
    ];
    statuses
        .iter()
        .enumerate()
        .map(|(n, status)| run(id, n as i64 + 1, *status, (n as i64 + 1) * 24 * HOUR))
        .collect()
}

/// `schedule.get`.
pub(crate) fn schedule_get(id: i64) -> Option<ScheduleTaskDetail> {
    let seed = SEEDS.get(usize::try_from(id - 1).ok()?)?;
    Some(ScheduleTaskDetail {
        task: view(id, seed),
        runs: runs_of(id),
    })
}

/// `schedule.runs`.
pub(crate) fn schedule_runs(task_id: Option<i64>) -> ScheduleRunPage {
    ScheduleRunPage {
        runs: runs_of(task_id.unwrap_or(1)),
        next_before: None,
    }
}

/// `search.status`: the index is open and up to date.
pub(crate) fn search_status() -> SearchStatus {
    SearchStatus {
        enabled: true,
        open: true,
        indexing: false,
        files: 1_284,
        documents: 96_410,
        last_pass_at: Some(now_ms() - 4 * MINUTE),
        error: None,
    }
}

const HITS: [(&str, &str, SearchRole, Option<&str>); 6] = [
    (
        "navak",
        "Переподключение к движку: пауза растёт вдвое, от 200 мс до потолка в 5 с, ответы 4xx не повторяются",
        SearchRole::Assistant,
        None,
    ),
    (
        "harbor-api",
        "почему send_order отдаёт первый же ответ 5xx наверх, а не повторяет запрос?",
        SearchRole::User,
        None,
    ),
    (
        "navak",
        "rg -n \"reconnect\" crates/navak-ipc/src --glob '*.rs'",
        SearchRole::ToolCall,
        Some("Bash"),
    ),
    (
        "очень-длинное-имя-проекта-для-проверки",
        "src/net/reconnect.rs:42:    let delay = backoff.next().unwrap_or(MAX_DELAY); // reconnect after a pause that grows",
        SearchRole::ToolOutput,
        Some("Read"),
    ),
    (
        "atlas-web",
        "Добавил повтор с нарастающей паузой в клиент WebSocket, reconnect теперь не шлёт старые подписки",
        SearchRole::Assistant,
        None,
    ),
    (
        "notes",
        "Заметка: reconnect в Caddy после смены сертификата не нужен, он перечитывает сам",
        SearchRole::User,
        None,
    ),
];

/// `search.query`: the same hits for any text, the query's words marked
/// where they occur.
pub(crate) fn search_query(query: &SearchQuery) -> SearchResults {
    let now = now_ms();
    let needle = query.text.trim().to_lowercase();
    let total = 64u64;
    let offset = query.offset.unwrap_or(0) as usize;
    let limit = query.limit.unwrap_or(30) as usize;
    let hits = (offset..(offset + limit).min(total as usize))
        .map(|n| {
            let (project, excerpt, role, tool) = HITS[n % HITS.len()];
            let lower = excerpt.to_lowercase();
            let highlights = if needle.is_empty() {
                Vec::new()
            } else {
                lower
                    .match_indices(&needle)
                    .filter(|(at, found)| {
                        excerpt.is_char_boundary(*at) && excerpt.is_char_boundary(at + found.len())
                    })
                    .map(|(at, found)| SearchHighlight {
                        start: at as u32,
                        end: (at + found.len()) as u32,
                    })
                    .collect()
            };
            SearchHit {
                agent: if n % 4 == 1 {
                    AgentKind::Codex
                } else {
                    AgentKind::Claude
                },
                agent_session_id: format!("history-{n}"),
                project: format!(r"C:\Projects\{project}"),
                time: now - (n as i64 + 1) * 5 * HOUR,
                role,
                tool: tool.map(str::to_owned),
                position: n as u64,
                excerpt: excerpt.to_owned(),
                highlights,
                session_id: None,
            }
        })
        .collect();
    SearchResults {
        total,
        hits,
        indexing: false,
    }
}

/// Synthetic grants for the devices settings page. No tokens or remote peers.
#[derive(Default)]
pub(super) struct Devices {
    revoked: std::sync::Mutex<std::collections::HashSet<String>>,
    pairing: std::sync::Mutex<Option<navak_ipc::PairingPhase>>,
    #[cfg(windows)]
    browser_offer: std::sync::Mutex<bool>,
}
impl Devices {
    const PAIR_ORIGIN: &'static str = "https://desk.example.test";
    const PAIR_ID: &'static str = "00000000000000000000000000000044";
    const PAIR_CODE: &'static str = "00112233445566778899aabbccddeeff";
    const PAIR_KEY: &'static str = "6a8d1baf4b1e9a27";
    // QR-M for PAIR_ORIGIN/pair#c=PAIR_CODE. Bit zero is the leftmost module.
    const SYMBOL: [u64; 37] = [
        0x1fd174007f,
        0x10586d8241,
        0x17453d3d5d,
        0x174e1e755d,
        0x175089255d,
        0x104a544d41,
        0x1fd555557f,
        0xd908900,
        0x7c77cbe7d,
        0x83201f183,
        0x186dd43d53,
        0x1344e51d0a,
        0x1d7ed7227c,
        0x894ea2bb1,
        0x139c33efd2,
        0x19f86e1596,
        0x1dcf21dcc8,
        0x83174ba1f,
        0x1e692df873,
        0x1360b8dd17,
        0x56f4fd5e7,
        0xa309836a6,
        0x138d55b464,
        0x11f008098a,
        0x1de7749774,
        0x12a18d89,
        0x1fdd3403ed,
        0x1aa8e16a8d,
        0x15fe470af3,
        0xb18aa7500,
        0x155522c07f,
        0x131cee5b41,
        0x1dffa1c95d,
        0x1170d4ad5d,
        0x1c1c2f955d,
        0x135c7ca041,
        0x1d635fc77f,
    ];

    fn pairing_scene() -> Option<String> {
        std::env::var("NAVAK_TEST_DEVICE_PAIRING")
            .ok()
            .filter(|s| matches!(s.as_str(), "scan" | "review" | "ended"))
    }

    pub(super) fn pairing_list(&self) -> Result<navak_ipc::Reply, navak_ipc::RpcError> {
        let scene = Self::pairing_scene();
        let pair = self
            .pairing
            .lock()
            .map_err(|_| navak_ipc::RpcError::internal("pairing fixture"))?;
        let pairings = pair
            .clone()
            .filter(|_| scene.as_deref() != Some("ended"))
            .map(|state| navak_ipc::PairingSummary {
                id: Self::PAIR_ID.into(),
                expires_at: now_ms().max(0) as u64 + 120_000,
                state,
            })
            .into_iter()
            .collect();
        Ok(navak_ipc::Reply::PairingList(navak_ipc::PairingList {
            origin: scene.map(|_| Self::PAIR_ORIGIN.into()),
            pairings,
        }))
    }

    pub(super) fn offer(&self, origin: &str) -> Result<navak_ipc::Reply, navak_ipc::RpcError> {
        let scene = Self::pairing_scene()
            .filter(|_| origin == Self::PAIR_ORIGIN)
            .ok_or_else(|| navak_ipc::RpcError::bad_request("pairing fixture not enabled"))?;
        let mut pair = self
            .pairing
            .lock()
            .map_err(|_| navak_ipc::RpcError::internal("pairing fixture"))?;
        *pair = Some(if scene == "review" {
            navak_ipc::PairingPhase::AwaitingConfirmation {
                device_name: "Pixel 9".into(),
                key_fingerprint: Self::PAIR_KEY.into(),
                check_code: "07".into(),
            }
        } else {
            navak_ipc::PairingPhase::Offered
        });
        let w = Self::SYMBOL.len();
        Ok(navak_ipc::Reply::PairingOffered(
            navak_ipc::PairingOffered {
                id: Self::PAIR_ID.into(),
                code: Self::PAIR_CODE.into(),
                expires_at: now_ms().max(0) as u64 + 120_000,
                qr_width: w as u16,
                qr_modules: Self::SYMBOL
                    .into_iter()
                    .flat_map(|row| (0..w).map(move |x| row & (1 << x) != 0))
                    .collect(),
            },
        ))
    }

    pub(super) fn decide(
        &self,
        id: &str,
        grant: Option<&navak_ipc::PairingConfirm>,
    ) -> Result<navak_ipc::Reply, navak_ipc::RpcError> {
        let mut pair = self
            .pairing
            .lock()
            .map_err(|_| navak_ipc::RpcError::internal("pairing fixture"))?;
        if id != Self::PAIR_ID || pair.is_none() {
            return Err(navak_ipc::RpcError::bad_request("unknown fixture pairing"));
        }
        if let Some(grant) = grant {
            if !matches!(&*pair, Some(navak_ipc::PairingPhase::AwaitingConfirmation {key_fingerprint,check_code,..}) if *key_fingerprint == grant.key_fingerprint && *check_code == grant.check_code)
            {
                return Err(navak_ipc::RpcError::bad_request("fixture claim changed"));
            }
            *pair = Some(navak_ipc::PairingPhase::Confirmed);
        } else {
            *pair = None;
        }
        Ok(navak_ipc::Reply::Done)
    }

    const FIRST: &'static str = "00000000000000000000000000000011";
    const SECOND: &'static str = "00000000000000000000000000000022";
    const THIRD: &'static str = "00000000000000000000000000000033";

    pub(super) fn list(
        &self,
        after: Option<&str>,
    ) -> Result<navak_ipc::DevicePage, navak_ipc::RpcError> {
        let revoked = self
            .revoked
            .lock()
            .map_err(|_| navak_ipc::RpcError::internal("device fixture unavailable"))?;
        let now = now_ms().max(0) as u64;
        let device = |id: &str, name: &str, scopes: &[&str], age: u64| navak_ipc::TrustedDevice {
            id: id.into(),
            name: name.into(),
            scopes: scopes.iter().map(|v| (*v).into()).collect(),
            created_at: now.saturating_sub(14 * 86_400_000),
            last_seen_at: now.saturating_sub(age),
            revoked_at: (id == Self::SECOND || revoked.contains(id)).then_some(now),
        };
        let (devices, next_cursor) = match after {
            None => (
                vec![
                    device(Self::FIRST, "Pixel", &["read", "send"], 5 * 60_000),
                    device(Self::SECOND, "Pixel", &["read"], 86_400_000),
                ],
                Some(Self::SECOND.into()),
            ),
            Some(Self::SECOND) => (
                vec![device(Self::THIRD, "iPad", &["read", "approve"], 900_000)],
                None,
            ),
            _ => return Err(navak_ipc::RpcError::bad_request("unknown fixture cursor")),
        };
        Ok(navak_ipc::DevicePage {
            devices,
            next_cursor,
        })
    }

    pub(super) fn revoke(&self, id: &str) -> Result<navak_ipc::DeviceRevoked, navak_ipc::RpcError> {
        let mut revoked = self
            .revoked
            .lock()
            .map_err(|_| navak_ipc::RpcError::internal("device fixture unavailable"))?;
        Ok(navak_ipc::DeviceRevoked {
            revoked: matches!(id, Self::FIRST | Self::THIRD) && revoked.insert(id.into()),
        })
    }
}

#[cfg(windows)]
impl Devices {
    /// The screenshot first requests a code from the unique synthetic Chromium row.
    pub(super) fn browser_pair_fixture(
        &self,
        request: navak_ipc::BrowserPairRequest,
    ) -> Result<navak_ipc::Reply, navak_ipc::RpcError> {
        use navak_ipc::BrowserPairRequest as Request;
        let mut issued = self
            .browser_offer
            .lock()
            .map_err(|_| navak_ipc::RpcError::internal("browser pairing fixture unavailable"))?;
        match request {
            Request::List => {}
            Request::Offer { port }
                if port == "00000000-0000-4000-8000-000000000051" && !*issued =>
            {
                *issued = true
            }
            _ => {
                return Err(navak_ipc::RpcError::conflict(
                    "browser pairing fixture changed",
                ));
            }
        }
        Ok(browser_pair_ports(*issued))
    }
}

#[cfg(windows)]
fn browser_pair_ports(offered: bool) -> navak_ipc::Reply {
    use navak_ipc::{
        BrowserPairPort, BrowserPairPorts, BrowserPairState, BrowserPairTicket, NativeBrowserFamily,
    };
    navak_ipc::Reply::BrowserPairs(BrowserPairPorts {
        stopped: false,
        browser_ports: vec![
            BrowserPairPort {
                port: "00000000-0000-4000-8000-000000000051".into(),
                family: NativeBrowserFamily::Chromium,
                pairing: if offered {
                    BrowserPairState::Offered {
                        ticket: BrowserPairTicket {
                            id: "00000000-0000-4000-8000-000000000061".into(),
                            code: "04275136".into(),
                        },
                        browser_confirmed: true,
                    }
                } else {
                    BrowserPairState::Available
                },
            },
            BrowserPairPort {
                port: "00000000-0000-4000-8000-000000000052".into(),
                family: NativeBrowserFamily::Firefox,
                pairing: BrowserPairState::Paired {
                    grant: "00000000-0000-4000-8000-000000000062".into(),
                },
            },
        ],
    })
}

/// A read-only status for the theme settings screenshot. The stand-in holds no keys.
pub(super) fn theme_peer_status() -> navak_ipc::Reply {
    use navak_ipc::{ThemePeerInfo, ThemePeerPhase, ThemePeerPreview, ThemePeerState};
    let peer = ThemePeerPreview {
        colors: false,
        installation: "8861af26-e48e-4d89-ba62-1bccfcae7b90".into(),
        origin: "https://laptop.example.test".into(),
        link: "40530b050846ae926ffdd838c4e9090159e0dd6826882a2b67db8430ac90658a".into(),
    };
    navak_ipc::Reply::ThemePeer(Box::new(ThemePeerState {
        supports_colors: true,
        installation: "8c603af3-245f-4b06-bc4b-66e499017f09".into(),
        origin: Some("https://desk.example.test".into()),
        offer: None,
        preview: None,
        peers: vec![
            ThemePeerInfo {
                peer,
                phase: ThemePeerPhase::Connected,
            },
            ThemePeerInfo {
                peer: ThemePeerPreview {
                    colors: true,
                    installation: "16e31479-663a-4038-8026-5da893e3b182".into(),
                    origin: "https://studio.example.test".into(),
                    link: "93b2ca70".repeat(8),
                },
                phase: ThemePeerPhase::Waiting,
            },
        ],
    }))
}

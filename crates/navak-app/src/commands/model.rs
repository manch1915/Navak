//! What the palette lists for a query, without GPUI.
//!
//! The palette opens on a [`Corpus`]: the commands the situation allows
//! and the sessions the panel shows, taken once at opening. [`rank`] scores
//! them against the query with `nucleo` (the fuzzy matcher of the `/` and
//! `@` menus: «ё» is «е», case does not count, every word must match),
//! adds a bonus for frequent and recent use ([`super::usage`]) and returns
//! [`Section`]s of at most [`SESSION_LIMIT`] sessions and [`COMMAND_LIMIT`]
//! commands: the palette's list measures every row it gets, so it never
//! gets thousands. With no query the palette shows the recently used
//! entries, then sessions in the panel's order, then every command by
//! group.
//!
//! A query starting with `>` lists commands only, `@` sessions only.
//! [`rank`] is pure and runs off the interface thread.

use std::ops::Range;

use super::Group;
use super::usage::{self, Usage};
use crate::composer::fuzzy::{self, Kind, Needle, Scratch};

/// The most sessions a query lists.
pub const SESSION_LIMIT: usize = 30;
/// The most commands a query lists.
pub const COMMAND_LIMIT: usize = 60;
/// The most recent entries an empty query lists.
pub const RECENT_LIMIT: usize = 8;
/// The most sessions an empty query lists.
pub const EMPTY_SESSIONS: usize = 20;

/// What an entry opens.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Choice {
    /// Runs the command with this action name.
    Command(&'static str),
    /// A command bound to its installed package and revision.
    Plugin {
        /// Installed package id.
        id: String,
        /// Enabled installation receipt.
        review: String,
        /// Activated local command id.
        command: String,
        /// This reviewed package reads the owner-selected session when invoked.
        uses_session: bool,
    },
    /// Opens the session with this id.
    Session(String),
    /// A new session of this agent (the palette's agent list).
    Agent(navak_core::model::AgentKind),
    /// A new session in this folder (the palette's folder list).
    Folder(String),
    /// A new session in a worktree of its own, made from the repository
    /// at this folder (the palette's folder list).
    WorktreeFolder(String),
    /// A new session on the provider row at this index of the new
    /// session's provider list.
    Provider(usize),
    /// Another agent (ACP) for a new session: the agent list's row that
    /// asks for a command, and the row that checks or adds the command
    /// typed. Listed whatever the query: the query is the command.
    AcpCommand,
    /// Adds the checked agent: its own row below the check, reached only by moving
    /// to it, never by a second Enter on the command.
    AcpAdd,
}

impl Choice {
    /// The key of its use ([`usage`]).
    pub fn usage_key(&self) -> String {
        match self {
            Choice::Plugin { id, command, .. } => format!("plugin:{id}:{command}"),
            Choice::Command(id) => usage::command_key(id),
            Choice::Session(id) => usage::session_key(id),
            Choice::Agent(agent) => format!("agent:{agent:?}"),
            Choice::Folder(path) => format!("folder:{path}"),
            Choice::WorktreeFolder(path) => format!("worktree:{path}"),
            Choice::Provider(index) => format!("provider:{index}"),
            Choice::AcpCommand => "acp-command".to_owned(),
            Choice::AcpAdd => "acp-add".to_owned(),
        }
    }

    /// Whether its use is counted: a pick of a new session's list is not
    /// a command or a session to bring back to the top.
    pub fn counted(&self) -> bool {
        matches!(self, Choice::Command(_) | Choice::Session(_))
    }
}

/// One entry of the corpus.
#[derive(Clone, Debug)]
pub struct Entry {
    /// What it opens.
    pub choice: Choice,
    /// What the user reads.
    pub title: String,
    /// The line beside it: the project of a session.
    pub detail: String,
    /// Extra words to match: search words, the project.
    pub words: String,
    /// A command's group; `None` for a session.
    pub group: Option<Group>,
    /// Listed but not chosen: choosing it leaves the palette open (an
    /// agent that cannot start a session, with the reason as its detail).
    pub inert: bool,
}

/// Everything the palette may list while open.
#[derive(Clone, Debug, Default)]
pub struct Corpus {
    /// Commands first, in registry order, then sessions in the panel's
    /// order.
    pub entries: Vec<Entry>,
}

/// Which entries a query lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Commands and sessions.
    All,
    /// `>`: commands only.
    Commands,
    /// `@`: sessions only.
    Sessions,
}

/// The mode of `query` and the text left to match.
pub fn parse(query: &str) -> (Mode, &str) {
    let trimmed = query.trim_start();
    if let Some(rest) = trimmed.strip_prefix('>') {
        (Mode::Commands, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix('@') {
        (Mode::Sessions, rest.trim())
    } else {
        (Mode::All, trimmed.trim_end())
    }
}

/// A heading of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    /// Used lately.
    Recent,
    /// Sessions.
    Sessions,
    /// Commands of a group.
    Commands(Group),
    /// Agents of a new session.
    Agents,
    /// Folders of a new session.
    Folders,
}

/// An entry that made the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Index into [`Corpus::entries`].
    pub entry: usize,
    /// Byte ranges of the title the query matched.
    pub highlights: Vec<Range<usize>>,
    /// The score, bonus included; 0 with no query.
    pub score: u32,
}

/// A heading and its entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    /// The heading.
    pub kind: SectionKind,
    /// Its entries, best first.
    pub hits: Vec<Hit>,
}

/// What the palette lists for one query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ranked {
    /// The query it answers.
    pub query: String,
    /// Non-empty sections, in the order shown.
    pub sections: Vec<Section>,
}

impl Ranked {
    /// How many entries it lists.
    pub fn len(&self) -> usize {
        self.sections.iter().map(|section| section.hits.len()).sum()
    }

    /// Whether it lists nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The entry at `section`, `row`.
    pub fn hit(&self, section: usize, row: usize) -> Option<&Hit> {
        self.sections.get(section)?.hits.get(row)
    }
}

/// The list for `query` over `corpus`, with uses from `usage` at `now_ms`.
pub fn rank(corpus: &Corpus, query: &str, usage: &Usage, now_ms: i64) -> Ranked {
    let (mode, text) = parse(query);
    let needle = Needle::parse(text);
    let sections = match needle {
        None => empty_query(corpus, mode, usage),
        Some(needle) => matched(corpus, mode, &needle, usage, now_ms),
    };
    Ranked {
        query: query.to_owned(),
        sections,
    }
}

fn wanted(entry: &Entry, mode: Mode) -> bool {
    matches!(
        (mode, &entry.choice),
        (Mode::All, _)
            | (Mode::Commands, Choice::Command(_) | Choice::Plugin { .. })
            | (Mode::Sessions, Choice::Session(_))
    )
}

#[cfg(test)]
mod pick_tests {
    use super::*;
    use navak_core::model::AgentKind;

    fn pick(choice: Choice, title: &str, inert: bool) -> Entry {
        Entry {
            choice,
            title: title.to_owned(),
            detail: String::new(),
            words: String::new(),
            group: None,
            inert,
        }
    }

    #[test]
    fn a_new_session_s_lists_come_in_their_own_order_and_filter_by_name() {
        let corpus = Corpus {
            entries: vec![
                pick(Choice::Agent(AgentKind::Claude), "Claude Code", false),
                pick(Choice::Agent(AgentKind::Codex), "Codex", true),
            ],
        };
        let all = rank(&corpus, "", &Usage::default(), 0);
        assert_eq!(all.sections.len(), 1);
        assert_eq!(all.sections[0].kind, SectionKind::Agents);
        assert_eq!(
            all.sections[0]
                .hits
                .iter()
                .map(|h| h.entry)
                .collect::<Vec<_>>(),
            [0, 1]
        );
        let codex = rank(&corpus, "codex", &Usage::default(), 0);
        assert_eq!(codex.len(), 1);
        assert_eq!(codex.sections[0].hits[0].entry, 1);
        let folders = Corpus {
            entries: vec![pick(
                Choice::Folder("C:\\work\\navak".to_owned()),
                "navak",
                false,
            )],
        };
        let ranked = rank(&folders, "nav", &Usage::default(), 0);
        assert_eq!(ranked.sections[0].kind, SectionKind::Folders);
        // Nothing of a new session counts as used.
        assert!(!Choice::Agent(AgentKind::Codex).counted());
        assert!(!Choice::Folder(String::new()).counted());
        assert!(Choice::Command("x").counted());
    }
}

fn plain(entry: usize) -> Hit {
    Hit {
        entry,
        highlights: Vec::new(),
        score: 0,
    }
}

/// The agents or folders of a new session, in the corpus's order or the
/// ranking's: such a corpus holds nothing else.
fn pick_sections(corpus: &Corpus, picks: Vec<Hit>) -> Vec<Section> {
    let mut agents = Vec::new();
    let mut folders = Vec::new();
    for hit in picks {
        match corpus.entries[hit.entry].choice {
            Choice::Agent(_) | Choice::AcpCommand | Choice::AcpAdd => agents.push(hit),
            _ => folders.push(hit),
        }
    }
    [
        (SectionKind::Agents, agents),
        (SectionKind::Folders, folders),
    ]
    .into_iter()
    .filter(|(_, hits)| !hits.is_empty())
    .map(|(kind, hits)| Section { kind, hits })
    .collect()
}

fn empty_query(corpus: &Corpus, mode: Mode, usage: &Usage) -> Vec<Section> {
    let picks: Vec<Hit> = corpus
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            matches!(
                entry.choice,
                Choice::Agent(_)
                    | Choice::Folder(_)
                    | Choice::WorktreeFolder(_)
                    | Choice::Provider(_)
                    | Choice::AcpCommand
                    | Choice::AcpAdd
            )
        })
        .take(SESSION_LIMIT)
        .map(|(index, _)| plain(index))
        .collect();
    let mut sections = pick_sections(corpus, picks);
    let mut taken = vec![false; corpus.entries.len()];
    if mode == Mode::All && !usage.is_empty() {
        let mut recent = Vec::new();
        for (key, _) in usage.recent() {
            if recent.len() >= RECENT_LIMIT {
                break;
            }
            if let Some(index) = corpus
                .entries
                .iter()
                .position(|entry| entry.choice.usage_key() == key)
            {
                taken[index] = true;
                recent.push(plain(index));
            }
        }
        if !recent.is_empty() {
            sections.push(Section {
                kind: SectionKind::Recent,
                hits: recent,
            });
        }
    }
    if mode != Mode::Commands {
        let limit = if mode == Mode::Sessions {
            SESSION_LIMIT
        } else {
            EMPTY_SESSIONS
        };
        let hits: Vec<Hit> = corpus
            .entries
            .iter()
            .enumerate()
            .filter(|(index, entry)| matches!(entry.choice, Choice::Session(_)) && !taken[*index])
            .take(limit)
            .map(|(index, _)| plain(index))
            .collect();
        if !hits.is_empty() {
            sections.push(Section {
                kind: SectionKind::Sessions,
                hits,
            });
        }
    }
    if mode != Mode::Sessions {
        for group in Group::ALL {
            let hits: Vec<Hit> = corpus
                .entries
                .iter()
                .enumerate()
                .filter(|(index, entry)| entry.group == Some(group) && !taken[*index])
                .map(|(index, _)| plain(index))
                .collect();
            if !hits.is_empty() {
                sections.push(Section {
                    kind: SectionKind::Commands(group),
                    hits,
                });
            }
        }
    }
    sections
}

fn matched(
    corpus: &Corpus,
    mode: Mode,
    needle: &Needle,
    usage: &Usage,
    now_ms: i64,
) -> Vec<Section> {
    let mut scratch = Scratch::default();
    let mut haystack = String::new();
    let mut sessions: Vec<Hit> = Vec::new();
    let mut commands: Vec<Hit> = Vec::new();
    let mut picks: Vec<Hit> = Vec::new();
    fuzzy::with_matcher(Kind::Words, |matcher| {
        for (index, entry) in corpus.entries.iter().enumerate() {
            if !wanted(entry, mode) {
                continue;
            }
            if matches!(entry.choice, Choice::AcpCommand | Choice::AcpAdd) {
                // The query may be the command it checks: always listed, last.
                picks.push(plain(index));
                continue;
            }
            haystack.clear();
            haystack.push_str(&entry.title);
            if !entry.words.is_empty() {
                haystack.push(' ');
                haystack.push_str(&entry.words);
            }
            let Some(score) = fuzzy::score(Some(needle), &haystack, matcher, &mut scratch) else {
                continue;
            };
            let bonus = usage::bonus(usage.get(&entry.choice.usage_key()), now_ms);
            let hit = Hit {
                entry: index,
                highlights: Vec::new(),
                score: score + bonus,
            };
            match entry.choice {
                Choice::Command(_) | Choice::Plugin { .. } => commands.push(hit),
                Choice::Session(_) => sessions.push(hit),
                Choice::Agent(_)
                | Choice::Folder(_)
                | Choice::WorktreeFolder(_)
                | Choice::Provider(_)
                | Choice::AcpCommand
                | Choice::AcpAdd => {
                    picks.push(hit);
                }
            }
        }
        let order = |a: &Hit, b: &Hit| b.score.cmp(&a.score).then(a.entry.cmp(&b.entry));
        sessions.sort_by(order);
        sessions.truncate(SESSION_LIMIT);
        commands.sort_by(order);
        commands.truncate(COMMAND_LIMIT);
        picks.sort_by(order);
        picks.truncate(SESSION_LIMIT);
        // Only what is shown is highlighted.
        for hit in sessions
            .iter_mut()
            .chain(commands.iter_mut())
            .chain(picks.iter_mut())
        {
            hit.highlights = fuzzy::highlights(
                Some(needle),
                &corpus.entries[hit.entry].title,
                matcher,
                &mut scratch,
            );
        }
    });
    let best = |hits: &[Hit]| hits.first().map_or(0, |hit| hit.score);
    let mut sections = pick_sections(corpus, picks);
    let session_section = (!sessions.is_empty()).then_some(Section {
        kind: SectionKind::Sessions,
        hits: sessions,
    });
    // Commands stay grouped, groups ordered by their best match.
    let mut groups: Vec<Section> = Vec::new();
    for hit in commands {
        let Some(group) = corpus.entries[hit.entry].group else {
            continue;
        };
        match groups
            .iter_mut()
            .find(|section| section.kind == SectionKind::Commands(group))
        {
            Some(section) => section.hits.push(hit),
            None => groups.push(Section {
                kind: SectionKind::Commands(group),
                hits: vec![hit],
            }),
        }
    }
    let command_best = groups.first().map_or(0, |section| best(&section.hits));
    match session_section {
        Some(section) if best(&section.hits) >= command_best => {
            sections.push(section);
            sections.extend(groups);
        }
        Some(section) => {
            sections.extend(groups);
            sections.push(section);
        }
        None => sections.extend(groups),
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::usage::{command_key, session_key};

    fn command(id: &'static str, title: &str, words: &str, group: Group) -> Entry {
        Entry {
            choice: Choice::Command(id),
            title: title.to_owned(),
            detail: String::new(),
            words: words.to_owned(),
            group: Some(group),
            inert: false,
        }
    }

    fn session(id: &str, title: &str, project: &str) -> Entry {
        Entry {
            choice: Choice::Session(id.to_owned()),
            title: title.to_owned(),
            detail: project.to_owned(),
            words: project.to_owned(),
            group: None,
            inert: false,
        }
    }

    fn corpus() -> Corpus {
        Corpus {
            entries: vec![
                command(
                    "sidebar::TogglePin",
                    "Закрепить или открепить сессию",
                    "pin",
                    Group::Session,
                ),
                command(
                    "sidebar::RenameSession",
                    "Переименовать сессию",
                    "rename",
                    Group::Session,
                ),
                command("feed::FeedTop", "Лента: к началу", "начало", Group::Feed),
                command("palette::ShowKeys", "Клавиши", "keys", Group::View),
                session("s1", "Ёлка и релиз", "navak"),
                session("s2", "Сборка релиза", "tide-web"),
                session("s3", "Отчёт по заказам", "kelp-docs"),
            ],
        }
    }

    fn titles(corpus: &Corpus, ranked: &Ranked) -> Vec<String> {
        ranked
            .sections
            .iter()
            .flat_map(|section| section.hits.iter())
            .map(|hit| corpus.entries[hit.entry].title.clone())
            .collect()
    }

    #[test]
    fn prefixes_pick_the_mode() {
        assert_eq!(parse("> pin"), (Mode::Commands, "pin"));
        assert_eq!(parse("@релиз "), (Mode::Sessions, "релиз"));
        assert_eq!(parse(" релиз"), (Mode::All, "релиз"));
        let corpus = corpus();
        let only_commands = rank(&corpus, ">", &Usage::default(), 0);
        assert!(
            only_commands
                .sections
                .iter()
                .all(|section| matches!(section.kind, SectionKind::Commands(_)))
        );
        let only_sessions = rank(&corpus, "@ре", &Usage::default(), 0);
        assert!(
            only_sessions
                .sections
                .iter()
                .all(|section| section.kind == SectionKind::Sessions)
        );
        assert_eq!(only_sessions.len(), 2);
    }

    #[test]
    fn cyrillic_matches_with_yo_as_ye_and_any_case() {
        let corpus = corpus();
        let ranked = rank(&corpus, "елка", &Usage::default(), 0);
        assert_eq!(titles(&corpus, &ranked), ["Ёлка и релиз"]);
        let ranked = rank(&corpus, "ПЕРЕИМ", &Usage::default(), 0);
        assert_eq!(titles(&corpus, &ranked), ["Переименовать сессию"]);
        // Highlights point into the shown title, «Ё» included.
        let ranked = rank(&corpus, "елк", &Usage::default(), 0);
        let hit = &ranked.sections[0].hits[0];
        assert_eq!(&"Ёлка и релиз"[hit.highlights[0].clone()], "Ёлк");
    }

    #[test]
    fn search_words_find_a_command_by_its_english_name() {
        let corpus = corpus();
        let ranked = rank(&corpus, "pin", &Usage::default(), 0);
        assert_eq!(
            titles(&corpus, &ranked)[0],
            "Закрепить или открепить сессию"
        );
        assert_eq!(
            ranked.sections[0].kind,
            SectionKind::Commands(Group::Session)
        );
    }

    #[test]
    fn frequent_and_recent_use_lifts_an_entry_among_equal_matches() {
        let corpus = corpus();
        let plain = rank(&corpus, "релиз", &Usage::default(), 0);
        let first_plain = titles(&corpus, &plain)[0].clone();
        let other = if first_plain == "Сборка релиза" {
            "s1"
        } else {
            "s2"
        };
        let mut usage = Usage::default();
        for _ in 0..5 {
            usage.record(session_key(other), 1_000);
        }
        let lifted = rank(&corpus, "релиз", &usage, 1_000);
        assert_ne!(titles(&corpus, &lifted)[0], first_plain);
    }

    #[test]
    fn an_empty_query_lists_recent_then_sessions_then_groups() {
        let corpus = corpus();
        let mut usage = Usage::default();
        usage.record(command_key("feed::FeedTop"), 10);
        usage.record(session_key("s3"), 20);
        let ranked = rank(&corpus, "", &usage, 30);
        let kinds: Vec<SectionKind> = ranked.sections.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            [
                SectionKind::Recent,
                SectionKind::Sessions,
                SectionKind::Commands(Group::Session),
                SectionKind::Commands(Group::View),
            ]
        );
        // Newest first; listed once.
        assert_eq!(
            titles(&corpus, &ranked)[..2],
            ["Отчёт по заказам".to_owned(), "Лента: к началу".to_owned()]
        );
        assert_eq!(ranked.len(), corpus.entries.len());
        // Nothing used yet: no recent section.
        let fresh = rank(&corpus, "", &Usage::default(), 30);
        assert_eq!(fresh.sections[0].kind, SectionKind::Sessions);
    }

    #[test]
    fn nothing_matches_gives_an_empty_list() {
        let ranked = rank(&corpus(), "zzqx", &Usage::default(), 0);
        assert!(ranked.is_empty());
        assert_eq!(ranked.query, "zzqx");
    }

    /// 500 commands and 5 000 sessions.
    fn large() -> Corpus {
        const TITLES: [&str; 6] = [
            "Сборка релиза {n}",
            "Отчёт по заказам за ноябрь {n}",
            "Fix the flaky test {n}",
            "Ревью PR {n} для kelp-docs",
            "Ёлочные игрушки {n}",
            "Миграция базы {n}",
        ];
        let mut entries = Vec::new();
        for n in 0..500 {
            entries.push(Entry {
                choice: Choice::Command("sidebar::TogglePin"),
                title: format!("Команда номер {n}: сделать что-то полезное"),
                detail: String::new(),
                words: format!("command {n} useful"),
                group: Some(Group::ALL[n % Group::ALL.len()]),
                inert: false,
            });
        }
        for n in 0..5_000 {
            entries.push(session(
                &format!("s{n}"),
                &TITLES[n % TITLES.len()].replace("{n}", &n.to_string()),
                ["navak", "tide-web", "kelp-docs"][n % 3],
            ));
        }
        Corpus { entries }
    }

    #[test]
    fn a_large_corpus_is_bounded_and_ranked() {
        let corpus = large();
        let ranked = rank(&corpus, "релиз", &Usage::default(), 0);
        let sessions = ranked
            .sections
            .iter()
            .find(|section| section.kind == SectionKind::Sessions)
            .map_or(0, |section| section.hits.len());
        assert_eq!(sessions, SESSION_LIMIT);
        assert!(ranked.len() <= SESSION_LIMIT + COMMAND_LIMIT);
        let empty = rank(&corpus, "", &Usage::default(), 0);
        assert!(empty.len() <= EMPTY_SESSIONS + 500);
    }

    /// The figure of the plan: 500 commands and 5 000 sessions ranked
    /// faster than a frame (16 ms), for each length of a typed query.
    /// Timing: run by hand in release
    /// (`cargo test -p navak-app --release --lib palette_timing -- --ignored --nocapture`).
    #[test]
    #[ignore = "timing, run by hand in release"]
    fn palette_timing_on_500_commands_and_5000_sessions() {
        use std::time::Instant;
        let corpus = large();
        let mut usage = Usage::default();
        for n in 0..300 {
            usage.record(session_key(&format!("s{n}")), n);
        }
        let mut worst_all = 0f64;
        for typed in [
            "р",
            "ре",
            "рел",
            "рели",
            "релиз",
            "релиз 4",
            "> ком",
            "@ёлоч",
        ] {
            let mut times = Vec::new();
            for _ in 0..21 {
                let start = Instant::now();
                std::hint::black_box(rank(&corpus, typed, &usage, 1_000));
                times.push(start.elapsed().as_secs_f64() * 1e3);
            }
            times.sort_by(f64::total_cmp);
            let worst = times[times.len() - 1];
            worst_all = worst_all.max(worst);
            println!(
                "rank {typed:?}: median {:.3} ms, worst {worst:.3} ms",
                times[10]
            );
        }
        println!("worst of all {worst_all:.3} ms");
        assert!(worst_all < 16.0, "slower than a frame: {worst_all:.3} ms");
    }
}

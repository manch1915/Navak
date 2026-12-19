//! The items of the `/` menu from `commands.list`: commands and skills that
//! work in a message (terminal-only ones are hidden), grouped by kind and
//! origin, filtered by the query.

use std::sync::Arc;
use std::time::{Duration, Instant};

use navak_core::model::{CommandEntry, CommandsOrigin, SessionId};

use super::buffer::ChipKind;
use super::fuzzy::{self, Kind, Needle, Scratch};
use super::menu::{Group, MenuItem, MenuNote};

/// A command list older than this is read again when the menu opens.
pub const FRESH_FOR: Duration = Duration::from_secs(30);

/// The command list of the open session as last read.
#[derive(Clone, Debug)]
pub struct CommandCache {
    session: SessionId,
    list: Arc<navak_ipc::CommandList>,
    at: Instant,
    /// The engine said the session's commands changed since.
    changed: bool,
}

impl CommandCache {
    /// The list of `session`, read at `at`.
    pub fn new(session: SessionId, list: navak_ipc::CommandList, at: Instant) -> Self {
        Self {
            session,
            list: Arc::new(list),
            at,
            changed: false,
        }
    }

    /// The list.
    pub fn list(&self) -> &Arc<navak_ipc::CommandList> {
        &self.list
    }

    /// Whether it still answers for `session` at `now`.
    pub fn is_fresh(&self, session: &SessionId, now: Instant) -> bool {
        &self.session == session && !self.changed && now.duration_since(self.at) < FRESH_FOR
    }

    /// `session.commands`: the engine's set of `session` changed.
    pub fn invalidate(&mut self, session: &SessionId) {
        if &self.session == session {
            self.changed = true;
        }
    }
}

/// The items for `text` typed after `/`, unsorted (the menu sorts), and the
/// remark the list's origin calls for.
pub fn items(
    entries: &[CommandEntry],
    origin: CommandsOrigin,
    text: &str,
) -> (Vec<MenuItem>, Option<MenuNote>) {
    let needle = Needle::parse(text);
    let mut scratch = Scratch::default();
    let items = fuzzy::with_matcher(Kind::Words, |matcher| {
        entries
            .iter()
            .filter(|entry| !entry.terminal_only)
            .filter_map(|entry| {
                // A match in the name counts in full; one in the description
                // only lets the row in, below any name match.
                let (score, highlights) =
                    match fuzzy::score(needle.as_ref(), &entry.name, matcher, &mut scratch) {
                        Some(score) => (
                            score.saturating_add(1 << 16),
                            fuzzy::highlights(needle.as_ref(), &entry.name, matcher, &mut scratch),
                        ),
                        None => {
                            let description = entry.description.as_deref()?;
                            let score =
                                fuzzy::score(needle.as_ref(), description, matcher, &mut scratch)?;
                            (score / 4, Vec::new())
                        }
                    };
                Some(MenuItem {
                    label: entry.name.clone(),
                    detail: entry.description.clone(),
                    hint: entry.argument_hint.clone(),
                    group: Group::of(entry.kind, &entry.source),
                    chip: ChipKind::Command(entry.name.clone()),
                    highlights,
                    score,
                })
            })
            .collect::<Vec<_>>()
    });
    let mut items = items;
    // With no query the rows read alphabetically within their groups.
    if needle.is_none() {
        items.sort_by_key(|item| item.label.to_lowercase());
    }
    let note = (origin == CommandsOrigin::Scanned).then_some(MenuNote::Scanned);
    (items, note)
}

#[cfg(test)]
mod tests {
    use navak_core::model::{CommandKind, CommandSource};

    use super::*;
    use crate::composer::menu::{Origin, Popup, Row};
    use crate::composer::trigger::query_at;

    fn entry(name: &str, kind: CommandKind, source: CommandSource) -> CommandEntry {
        CommandEntry {
            name: name.to_owned(),
            kind,
            description: Some(format!("about {name}")),
            argument_hint: (name == "review").then(|| "[pr-number]".to_owned()),
            source,
            terminal_only: name == "doctor",
        }
    }

    /// What `init` of a recorded session lists, and a few of each origin.
    fn list() -> Vec<CommandEntry> {
        use CommandKind::{Command, Skill};
        vec![
            entry("deep-research", Skill, CommandSource::User),
            entry("design", Skill, CommandSource::User),
            entry("ёлка-проверка", Skill, CommandSource::Project),
            entry("review", Command, CommandSource::Agent),
            entry("compact", Command, CommandSource::Agent),
            entry("deploy", Command, CommandSource::Project),
            entry("doctor", Command, CommandSource::Agent),
        ]
    }

    fn open(text: &str) -> Popup {
        let mut popup = Popup::new();
        let query = query_at(text, text.len(), &[]);
        popup.follow(query.as_ref());
        let (items, note) = items(
            &list(),
            CommandsOrigin::Live,
            &query.map(|q| q.text).unwrap_or_default(),
        );
        assert!(popup.set_items(
            crate::composer::TriggerKind::Command,
            text.trim_start_matches('/'),
            items,
            note
        ));
        popup
    }

    fn labels(popup: &Popup) -> Vec<String> {
        let menu = popup.menu().expect("open");
        menu.rows()
            .iter()
            .map(|row| match row {
                Row::Heading(group) => format!("# {group:?}"),
                Row::Item(index) => menu.items()[*index].label.clone(),
            })
            .collect()
    }

    #[test]
    fn with_no_query_groups_go_project_user_agent_and_terminal_ones_are_hidden() {
        let popup = open("/");
        assert_eq!(
            labels(&popup),
            [
                "# Skills(Project)",
                "ёлка-проверка",
                "# Commands(Project)",
                "deploy",
                "# Skills(User)",
                "deep-research",
                "design",
                "# Commands(Agent)",
                "compact",
                "review",
            ]
        );
        assert_eq!(
            popup
                .menu()
                .and_then(|m| m.selected())
                .map(|i| i.label.as_str()),
            Some("ёлка-проверка"),
            "the first item is selected, not the heading"
        );
    }

    #[test]
    fn a_query_filters_with_yo_as_ye_and_the_best_group_comes_first() {
        let popup = open("/елка");
        assert_eq!(labels(&popup), ["# Skills(Project)", "ёлка-проверка"]);
        let popup = open("/de");
        let shown = labels(&popup);
        assert!(shown.contains(&"deep-research".to_owned()));
        assert!(shown.contains(&"deploy".to_owned()));
        assert!(!shown.contains(&"doctor".to_owned()), "terminal-only");
    }

    #[test]
    fn a_scanned_list_says_built_in_commands_are_missing() {
        let (_, note) = items(&list(), CommandsOrigin::Scanned, "");
        assert_eq!(note, Some(MenuNote::Scanned));
        let (_, note) = items(&list(), CommandsOrigin::Live, "");
        assert_eq!(note, None);
    }

    #[test]
    fn the_argument_hint_and_the_group_come_along() {
        let (items, _) = items(&list(), CommandsOrigin::Live, "review");
        let review = items.iter().find(|i| i.label == "review").expect("review");
        assert_eq!(review.hint.as_deref(), Some("[pr-number]"));
        assert_eq!(review.group, Group::Commands(Origin::Agent));
        assert_eq!(review.chip, ChipKind::Command("review".to_owned()));
    }

    #[test]
    fn a_change_of_the_sessions_commands_makes_the_list_stale() {
        let at = std::time::Instant::now();
        let list = navak_ipc::CommandList {
            origin: CommandsOrigin::Scanned,
            commands: list(),
            capabilities: navak_core::model::AgentCapabilities::default(),
        };
        let a = SessionId("a".to_owned());
        let mut cache = CommandCache::new(a.clone(), list, at);
        assert!(cache.is_fresh(&a, at));
        assert!(!cache.is_fresh(&SessionId("b".to_owned()), at));
        cache.invalidate(&SessionId("b".to_owned()));
        assert!(
            cache.is_fresh(&a, at),
            "another session's change counts for nothing"
        );
        cache.invalidate(&a);
        assert!(
            !cache.is_fresh(&a, at),
            "the menu kept the list the engine said had changed"
        );
        assert!(!cache.is_fresh(&a, at + FRESH_FOR));
    }

    #[test]
    fn two_thousand_commands_filter_in_a_few_milliseconds() {
        let many: Vec<CommandEntry> = (0..2000)
            .map(|n| {
                entry(
                    &format!("skill-{n:04}-проверка"),
                    CommandKind::Skill,
                    CommandSource::User,
                )
            })
            .collect();
        let start = std::time::Instant::now();
        let (items, _) = items(&many, CommandsOrigin::Live, "пров 12");
        let took = start.elapsed();
        assert!(!items.is_empty());
        // Generous for a debug build on a busy machine; a release build
        // takes well under a millisecond.
        assert!(took < std::time::Duration::from_millis(500), "{took:?}");
    }
}

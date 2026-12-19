//! Runs of work: the reasoning and tool calls that follow one another in a
//! turn, shown folded into one quiet line of what was done («Thought once ·
//! read 2 files · 1 command»).
//!
//! A run is the longest stretch of reasoning and tool rows of one turn with
//! no answer text, message or turn end between them. Its first row (the
//! lead) carries the line; the other rows are hidden while the run is
//! folded. Some rows stand out and stay visible folded: a failed call (it
//! opens by itself, as before), and the work still under way at the end of
//! the feed. Runs start folded; what the reader opens stays open, keyed by
//! the lead's id, and every row of a run it opens or closes is touched so the
//! view measures it again.

use std::ops::Range;

use navak_core::event::ToolKind as AgentKind;
use serde_json::Value;

use super::entry::{Body, Source};
use super::{EntryView, Feed, ToolCard, ToolKind};

/// What one run did, by kind of work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    /// Pieces of reasoning.
    pub thoughts: u32,
    /// Files read.
    pub reads: u32,
    /// Files edited or written.
    pub edits: u32,
    /// Commands run.
    pub commands: u32,
    /// Searches of files or the web.
    pub searches: u32,
    /// Pages fetched.
    pub fetches: u32,
    /// Sub-agents started.
    pub subagents: u32,
    /// Any other call: MCP tools, plan updates, unknown tools.
    pub other: u32,
    /// Calls that failed.
    pub errors: u32,
}

impl Activity {
    fn add(&mut self, view: &EntryView<'_>) {
        match view {
            EntryView::Thinking { .. } => self.thoughts += 1,
            EntryView::Tool(card) => {
                let count = match work_kind(card) {
                    ToolKind::Read => &mut self.reads,
                    ToolKind::Edit | ToolKind::Write => &mut self.edits,
                    ToolKind::Command => &mut self.commands,
                    ToolKind::Search => &mut self.searches,
                    ToolKind::Fetch => &mut self.fetches,
                    ToolKind::Subagent => &mut self.subagents,
                    ToolKind::Todo | ToolKind::Mcp | ToolKind::Other => &mut self.other,
                };
                *count += 1;
                if card.is_error() {
                    self.errors += 1;
                }
            }
            _ => {}
        }
    }
}

/// How a row of the feed shows with runs folded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fold {
    /// Not part of a run: shown as it is.
    Plain,
    /// The first row of a run: the run's line, then the row itself when
    /// `shows_self`.
    Lead {
        /// The rows of the run.
        run: Range<usize>,
        /// The reader opened the run.
        open: bool,
        /// What the run did.
        activity: Activity,
        /// The row itself shows under the line.
        shows_self: bool,
    },
    /// Another row of a run.
    Member {
        /// Shown: the run is open, or the row stands out.
        shown: bool,
    },
}

impl Fold {
    /// Whether the row takes any room: a hidden member takes none.
    pub fn is_shown(&self) -> bool {
        !matches!(self, Self::Member { shown: false })
    }

    /// What the view's layout of the row depends on: rows whose signature
    /// changes are measured again.
    pub fn signature(&self) -> (u8, bool, bool) {
        match self {
            Self::Plain => (0, false, false),
            Self::Lead {
                open, shows_self, ..
            } => (1, *open, *shows_self),
            Self::Member { shown } => (2, *shown, false),
        }
    }
}

/// The kind of work of a call, from its kind or name alone: cheap enough to
/// run over every row of a run on each change, unlike the card's summary.
pub fn work_kind(card: &ToolCard<'_>) -> ToolKind {
    match card.kind {
        Some(AgentKind::Shell) => ToolKind::Command,
        Some(AgentKind::Read) => ToolKind::Read,
        Some(AgentKind::Edit) => ToolKind::Edit,
        Some(AgentKind::Search) => ToolKind::Search,
        Some(AgentKind::Mcp) => ToolKind::Mcp,
        Some(AgentKind::Plan) => ToolKind::Todo,
        Some(AgentKind::Web) => {
            let url = card.canonical.and_then(|c| c.url.as_deref()).or_else(|| {
                card.input
                    .and_then(|input| input.get("url"))
                    .and_then(Value::as_str)
            });
            if url.is_some() {
                ToolKind::Fetch
            } else {
                ToolKind::Search
            }
        }
        Some(AgentKind::Other) | None => kind_by_name(card.name.unwrap_or_default()),
    }
}

/// The kind of a call by Claude Code's tool name, as the card's summary
/// names it.
fn kind_by_name(name: &str) -> ToolKind {
    match name {
        "Read" | "NotebookRead" => ToolKind::Read,
        "Edit" | "MultiEdit" | "NotebookEdit" => ToolKind::Edit,
        "Write" => ToolKind::Write,
        "Bash" | "PowerShell" => ToolKind::Command,
        "Grep" | "Glob" | "WebSearch" => ToolKind::Search,
        "WebFetch" => ToolKind::Fetch,
        "Task" | "Agent" => ToolKind::Subagent,
        "TodoWrite" => ToolKind::Todo,
        _ if name.starts_with("mcp__") => ToolKind::Mcp,
        _ => ToolKind::Other,
    }
}

impl Feed {
    /// Whether the row at `index` is reasoning or a tool call.
    fn is_work(&self, index: usize) -> bool {
        self.entries
            .get(index)
            .is_some_and(|entry| matches!(entry.body, Body::Tool(_) | Body::Thinking(_)))
    }

    /// Whether rows `a` and `b` belong to one run, given both are work.
    fn same_turn(&self, a: usize, b: usize) -> bool {
        match (self.entries.get(a), self.entries.get(b)) {
            (Some(a), Some(b)) => a.turn == b.turn,
            _ => false,
        }
    }

    /// The rows of the run the row at `index` belongs to.
    pub fn run_at(&self, index: usize) -> Option<Range<usize>> {
        if !self.is_work(index) {
            return None;
        }
        let mut start = index;
        while start > 0 && self.is_work(start - 1) && self.same_turn(start - 1, index) {
            start -= 1;
        }
        let mut end = index + 1;
        while self.is_work(end) && self.same_turn(end, index) {
            end += 1;
        }
        Some(start..end)
    }

    /// Whether the reader opened the run that starts at row `start`.
    fn run_open(&self, start: usize) -> bool {
        self.entries
            .get(start)
            .is_some_and(|entry| self.open_runs.contains(&entry.id))
    }

    /// Opens or closes the run the row at `index` belongs to; `false` when
    /// the row is in none.
    pub fn toggle_run(&mut self, index: usize) -> bool {
        match self.run_at(index) {
            Some(run) => {
                let open = !self.run_open(run.start);
                self.set_run_open(run, open);
                true
            }
            None => false,
        }
    }

    /// Opens the run the row at `index` belongs to, if it is folded.
    pub fn open_run(&mut self, index: usize) {
        if let Some(run) = self.run_at(index)
            && !self.run_open(run.start)
        {
            self.set_run_open(run, true);
        }
    }

    fn set_run_open(&mut self, run: Range<usize>, open: bool) {
        let Some(lead) = self.id_at(run.start) else {
            return;
        };
        if open {
            self.open_runs.insert(lead);
        } else {
            self.open_runs.remove(&lead);
        }
        // Every row of the run changes its height.
        for index in run {
            if let Some(id) = self.id_at(index) {
                self.ids.touch(id);
            }
        }
    }

    /// Whether the row at `index` stays visible in its folded run `run`: a
    /// failed call, and work still under way at the end of the feed.
    fn stands_out(&self, index: usize, run: &Range<usize>) -> bool {
        let at_end = run.end == self.entries.len();
        match self.entries.get(index).map(|entry| &entry.body) {
            Some(Body::Thinking(source)) => at_end && matches!(source, Source::Live(_)),
            Some(Body::Tool(_)) => match self.entry(index) {
                Some(EntryView::Tool(card)) => card.is_error() || (at_end && card.is_running()),
                _ => false,
            },
            _ => false,
        }
    }

    /// What the run in `run` did.
    pub fn activity(&self, run: Range<usize>) -> Activity {
        let mut activity = Activity::default();
        for index in run {
            if let Some(view) = self.entry(index) {
                activity.add(&view);
            }
        }
        activity
    }

    /// How the row at `index` shows; walks its run, so a caller drawing
    /// many rows uses [`Self::folds`].
    pub fn fold(&self, index: usize) -> Fold {
        match self.run_at(index) {
            None => Fold::Plain,
            Some(run) => self.fold_in(index, &run, None),
        }
    }

    fn fold_in(&self, index: usize, run: &Range<usize>, activity: Option<Activity>) -> Fold {
        let open = self.run_open(run.start);
        let shown = open || self.stands_out(index, run);
        if index == run.start {
            Fold::Lead {
                run: run.clone(),
                open,
                activity: activity.unwrap_or_else(|| self.activity(run.clone())),
                shows_self: shown,
            }
        } else {
            Fold::Member { shown }
        }
    }

    /// How every row shows, in one pass.
    pub fn folds(&self) -> Vec<Fold> {
        let len = self.entries.len();
        let mut out = Vec::with_capacity(len);
        let mut index = 0;
        while index < len {
            match self.run_at(index) {
                None => {
                    out.push(Fold::Plain);
                    index += 1;
                }
                Some(run) => {
                    let activity = self.activity(run.clone());
                    for row in run.clone() {
                        out.push(self.fold_in(row, &run, Some(activity)));
                    }
                    index = run.end;
                }
            }
        }
        out
    }

    /// Whether the row at `index` takes any room: what the keyboard cursor
    /// may stand on.
    pub fn is_shown(&self, index: usize) -> bool {
        match self.run_at(index) {
            None => true,
            Some(run) => {
                index == run.start || self.run_open(run.start) || self.stands_out(index, &run)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::feed::tests::{
        answer, call, live, opened, result, started, thought, turn_end, user,
    };

    /// 0 user, 1 thought, 2 read, 3 edit (failed), 4 bash, 5 answer,
    /// 6 grep, 7 end.
    fn sample() -> Feed {
        opened(vec![
            user("u1", "поправь"),
            thought("th", "смотрю"),
            call("c1", "t1", "Read", json!({ "file_path": "a.rs" })),
            result("t1", "1\tfn a() {}", false),
            call("c2", "t2", "Edit", json!({ "file_path": "a.rs" })),
            result("t2", "no match", true),
            call("c3", "t3", "Bash", json!({ "command": "cargo test" })),
            result("t3", "ok", false),
            answer("a1", "готово"),
            call("c4", "t4", "Grep", json!({ "pattern": "x" })),
            result("t4", "a.rs", false),
            turn_end(Some("e1")),
        ])
    }

    #[test]
    fn a_run_is_the_work_between_texts_of_one_turn() {
        let feed = sample();
        assert_eq!(feed.run_at(0), None);
        assert_eq!(feed.run_at(1), Some(1..5));
        assert_eq!(feed.run_at(3), Some(1..5));
        assert_eq!(feed.run_at(5), None);
        assert_eq!(feed.run_at(6), Some(6..7));
        assert_eq!(feed.run_at(7), None);
    }

    #[test]
    fn a_folded_run_shows_its_line_and_only_the_failed_call() {
        let feed = sample();
        let folds = feed.folds();
        let Fold::Lead {
            run,
            open,
            activity,
            shows_self,
        } = &folds[1]
        else {
            panic!("row 1 leads: {:?}", folds[1]);
        };
        assert_eq!(run, &(1..5));
        assert!(!open);
        assert!(!shows_self, "finished reasoning hides");
        assert_eq!(
            *activity,
            Activity {
                thoughts: 1,
                reads: 1,
                edits: 1,
                commands: 1,
                errors: 1,
                ..Activity::default()
            }
        );
        assert_eq!(folds[2], Fold::Member { shown: false });
        assert_eq!(folds[3], Fold::Member { shown: true }, "the failed edit");
        assert_eq!(folds[4], Fold::Member { shown: false });
        assert_eq!(folds[5], Fold::Plain);
        assert!(!feed.is_shown(2));
        assert!(feed.is_shown(3));
        // The one-pass answer matches the row-by-row one.
        for (index, fold) in folds.iter().enumerate() {
            assert_eq!(&feed.fold(index), fold, "row {index}");
        }
    }

    #[test]
    fn opening_a_run_shows_every_row_and_closing_folds_it_again() {
        let mut feed = sample();
        feed.take_changes();
        assert!(feed.toggle_run(3), "a member opens its run");
        assert!((1..5).all(|row| feed.is_shown(row)));
        assert!(matches!(feed.fold(1), Fold::Lead { open: true, .. }));
        // Every row of the run is measured again.
        let changes = feed.take_changes();
        assert_eq!(changes.diff.updated, vec![1, 2, 3, 4]);
        assert!(feed.toggle_run(1));
        assert!(!feed.is_shown(2));
        assert!(!feed.toggle_run(5), "an answer is in no run");
    }

    #[test]
    fn an_opened_run_stays_open_when_more_work_joins_it() {
        let mut feed = opened(vec![
            user("u1", "go"),
            call("c1", "t1", "Read", json!({ "file_path": "a.rs" })),
            result("t1", "x", false),
        ]);
        feed.toggle_run(1);
        live(
            &mut feed,
            [
                call("c2", "t2", "Bash", json!({ "command": "ls" })),
                result("t2", "ok", false),
            ],
        );
        assert_eq!(feed.run_at(1), Some(1..3));
        assert!(feed.is_shown(2));
    }

    #[test]
    fn the_call_under_way_at_the_end_shows_until_the_turn_moves_on() {
        let mut feed = opened(vec![
            user("u1", "go"),
            call("c1", "t1", "Read", json!({ "file_path": "a.rs" })),
            result("t1", "x", false),
        ]);
        live(&mut feed, [started("t2", "Bash")]);
        assert_eq!(feed.run_at(1), Some(1..3));
        assert_eq!(feed.fold(2), Fold::Member { shown: true }, "running");
        live(&mut feed, [result("t2", "done", false)]);
        assert_eq!(feed.fold(2), Fold::Member { shown: false }, "finished");
    }

    #[test]
    fn kinds_by_name_agree_with_the_card_summary() {
        for name in [
            "Read",
            "Edit",
            "MultiEdit",
            "Write",
            "Bash",
            "Grep",
            "Glob",
            "WebSearch",
            "WebFetch",
            "Task",
            "TodoWrite",
            "mcp__github__issue",
            "Mystery",
        ] {
            assert_eq!(
                kind_by_name(name),
                crate::feed::summarize(name, None, None, 0).kind,
                "{name}"
            );
        }
    }
}

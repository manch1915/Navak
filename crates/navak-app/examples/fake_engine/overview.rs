//! The stand-in engine's answers for the overview cards: `git.diff` of any
//! session (a handful of changed files, one staged), `outbox.list` (three
//! entries waiting, none decided) and `limits.get` (Claude's five hours and
//! week). Made-up paths and counts only.

use navak_core::limits::{LimitSource, LimitState, LimitWindow};
use navak_core::model::{AgentKind, SessionId};
use navak_core::outbox::{OutboxEntry, OutboxState, TextSource};
use navak_ipc::{
    AgentLimits, DiffTarget, GitContent, GitDiff, GitDiffQuery, GitFileDiff, GitFileStatus,
    GitHunk, LimitWindowView, LimitsView, OutboxPage, OutboxQuery,
};

use super::now_ms;

fn hunk(added: usize, removed: usize) -> GitHunk {
    let mut lines = vec![" fn context() {}".to_owned()];
    lines.extend((0..removed).map(|n| format!("-old line {n}")));
    lines.extend((0..added).map(|n| format!("+new line {n}")));
    GitHunk {
        id: format!("{:016x}", added * 1000 + removed),
        old_start: 1,
        old_lines: u32::try_from(removed + 1).unwrap_or(u32::MAX),
        new_start: 1,
        new_lines: u32::try_from(added + 1).unwrap_or(u32::MAX),
        section: String::new(),
        lines,
        crlf: false,
        no_newline: Vec::new(),
        mark: None,
    }
}

fn file(path: &str, status: GitFileStatus, added: usize, removed: usize) -> GitFileDiff {
    GitFileDiff {
        path: path.to_owned(),
        old_path: None,
        status,
        similarity: None,
        content: GitContent::Text,
        hunks: vec![hunk(added, removed)],
        truncated: false,
        revision: format!("rev-{path}"),
    }
}

/// `git.diff`: the same working tree for every session.
pub(crate) fn diff(query: &GitDiffQuery) -> GitDiff {
    let files = match query.target {
        DiffTarget::Staged => vec![file("src/net/reconnect.rs", GitFileStatus::Modified, 4, 1)],
        _ => vec![
            file("src/net/reconnect.rs", GitFileStatus::Modified, 8, 2),
            file("src/net/backoff.rs", GitFileStatus::Modified, 4, 9),
            file("src/session/hooks.rs", GitFileStatus::Modified, 2, 1),
            file("tests/reconnect.rs", GitFileStatus::Untracked, 38, 0),
            file("docs/net.md", GitFileStatus::Modified, 1, 1),
        ],
    };
    GitDiff {
        target: query.target,
        base: None,
        files,
        truncated: false,
    }
}

fn entry(n: u32, class: &str, recipient: &str, text: &str, ago_ms: i64) -> OutboxEntry {
    OutboxEntry {
        id: format!("out-{n}"),
        session_id: SessionId("fake-session".to_owned()),
        class: class.to_owned(),
        recipient: recipient.to_owned(),
        text: text.to_owned(),
        source: TextSource::Agent,
        translation: None,
        idempotency_key: format!("key-{n}"),
        state: OutboxState::Pending,
        cwd: None,
        edited: false,
        revision: 0,
        failure: None,
        created_at: now_ms() - ago_ms,
        decided_at: None,
        finished_at: None,
        result: None,
        mcp: None,
    }
}

/// `outbox.list`: three entries wait; the journal is empty.
pub(crate) fn outbox(query: &OutboxQuery) -> OutboxPage {
    if query.state != Some(OutboxState::Pending) {
        return OutboxPage::default();
    }
    OutboxPage {
        entries: vec![
            entry(3, "message", "#releases", "Version 2.3 is out", 60_000),
            entry(
                2,
                "pull_request",
                "github: fix/reconnect → main",
                "Reconnect with a growing pause",
                240_000,
            ),
            entry(
                1,
                "git_push",
                "fix/reconnect → origin/main, 3 commits",
                "git push origin fix/reconnect:main",
                480_000,
            ),
        ],
        next_before: None,
    }
}

fn window(window: LimitWindow, used: f64, resets_in_ms: i64, state: LimitState) -> LimitWindowView {
    let now = now_ms();
    LimitWindowView {
        window,
        used: Some(used),
        resets_at: Some((now + resets_in_ms) / 1000),
        source: LimitSource::StreamEvent,
        received_at: now - 120_000,
        age_ms: 120_000,
        current: true,
        state,
    }
}

/// `limits.get`: Claude's default account, the five hours past the warning.
pub(crate) fn limits() -> LimitsView {
    LimitsView {
        now: now_ms(),
        warn_percent: 80,
        pause_percent: 95,
        pause_queue: true,
        accounts: vec![AgentLimits {
            agent: AgentKind::Claude,
            provider: None,
            profile: navak_ipc::LIMITS_PROFILE.to_owned(),
            state: LimitState::Normal,
            queue_held: false,
            resume_at: None,
            windows: vec![
                window(
                    LimitWindow::FiveHour,
                    0.62,
                    100 * 60_000,
                    LimitState::Normal,
                ),
                window(
                    LimitWindow::Week,
                    0.38,
                    4 * 24 * 3_600_000,
                    LimitState::Normal,
                ),
            ],
            rejection: None,
        }],
    }
}

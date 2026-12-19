//! Claude Desktop's own record of its scheduled tasks: schedule, folder and on/off.
//!
//! The format is not documented. It was found on a Windows machine with Claude Desktop in
//! December 2026: `claude-code-sessions/<account>/<organisation>/scheduled-tasks.json`
//! under the app's data folder, an object with a `scheduledTasks` array whose entries
//! carry `id` (the task's folder name), `cronExpression` (five fields, local time),
//! `cwd`, `enabled` and more that is not used here. Every field is read on its own and a
//! field of an unexpected type only costs that field, so a change in the format leaves
//! the task to be set up by hand instead of failing the import.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use navak_files::{ReadOptions, RelPath, Root};
use serde_json::Value;

use crate::import::{MAX_DESKTOP_FILES, MAX_DESKTOP_STATE_BYTES, MAX_TASKS, read_text};

/// The name of the file holding the schedules.
const STATE_FILE: &str = "scheduled-tasks.json";
/// The folder under the app's data folder that holds one state file per account.
const SESSIONS_DIR: &str = "claude-code-sessions";

/// One task as Claude Desktop records it; each field is `None` when absent or of an
/// unexpected type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DesktopEntry {
    pub(crate) cron: Option<String>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) enabled: Option<bool>,
    /// Some field had a type other than expected.
    pub(crate) odd_fields: bool,
    /// More than one state file has an entry for this task.
    pub(crate) ambiguous: bool,
}

/// What the state files gave.
#[derive(Debug, Default)]
pub(crate) struct DesktopState {
    pub(crate) entries: BTreeMap<String, DesktopEntry>,
    /// State files found.
    pub(crate) files_found: usize,
    /// State files that could not be read or were not in the expected shape.
    pub(crate) files_unreadable: usize,
}

/// Accumulates matching records across the bounded state files and detects conflicting values.
pub(crate) fn read_state(data_dir: &Path, wanted: &BTreeSet<&str>, state: &mut DesktopState) {
    let Ok(root) = Root::new(data_dir) else {
        return;
    };
    for rel in state_files(&root) {
        state.files_found += 1;
        let options = ReadOptions {
            page_bytes: MAX_DESKTOP_STATE_BYTES as usize,
            max_file_bytes: MAX_DESKTOP_STATE_BYTES,
            ..ReadOptions::default()
        };
        let Ok(text) = read_text(&root, &rel, &options) else {
            state.files_unreadable += 1;
            continue;
        };
        if merge(&text.text, wanted, &mut state.entries).is_none() {
            state.files_unreadable += 1;
        }
    }
}

/// Relative paths of `claude-code-sessions/*/*/scheduled-tasks.json`, at most
/// [`MAX_DESKTOP_FILES`]. Links are not entered: the listing skips them and the read
/// refuses a path through one.
fn state_files(root: &Root) -> Vec<RelPath> {
    let mut found = Vec::new();
    let sessions = root.path().join(SESSIONS_DIR);
    for account in plain_dirs(&sessions) {
        for org in plain_dirs(&sessions.join(&account)) {
            if found.len() >= MAX_DESKTOP_FILES {
                return found;
            }
            let rel = RelPath::parse(&format!("{SESSIONS_DIR}/{account}/{org}/{STATE_FILE}"));
            if let Ok(rel) = rel
                && sessions
                    .join(&account)
                    .join(&org)
                    .join(STATE_FILE)
                    .is_file()
            {
                found.push(rel);
            }
        }
    }
    found
}

/// Names of plain directories directly in `dir`, sorted, links left out.
pub(crate) fn plain_dirs(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .take(MAX_TASKS * 4)
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Adds the entries of one state file; `None` when it is not the expected shape.
fn merge(
    text: &str,
    wanted: &BTreeSet<&str>,
    entries: &mut BTreeMap<String, DesktopEntry>,
) -> Option<()> {
    let value: Value = serde_json::from_str(text).ok()?;
    let tasks = value.get("scheduledTasks")?.as_array()?;
    // MAX_TASKS bounds the chosen folders. Their records and any conflicting copies
    // may occur anywhere in a size-limited Desktop state file.
    for task in tasks {
        let Some(id) = task.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !wanted.contains(id) {
            continue;
        }
        let entry = entry(task);
        match entries.get_mut(id) {
            Some(existing) if *existing != entry => existing.ambiguous = true,
            Some(_) => {}
            None => {
                entries.insert(id.to_owned(), entry);
            }
        }
    }
    Some(())
}

fn entry(task: &Value) -> DesktopEntry {
    let mut out = DesktopEntry::default();
    match task.get("cronExpression") {
        Some(Value::String(s)) => out.cron = Some(s.clone()),
        Some(Value::Null) | None => {}
        Some(_) => out.odd_fields = true,
    }
    match task.get("cwd") {
        Some(Value::String(s)) if !s.trim().is_empty() => out.cwd = Some(PathBuf::from(s)),
        Some(Value::String(_) | Value::Null) | None => {}
        Some(_) => out.odd_fields = true,
    }
    match task.get("enabled") {
        Some(Value::Bool(b)) => out.enabled = Some(*b),
        Some(Value::Null) | None => {}
        Some(_) => out.odd_fields = true,
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_of_an_unexpected_type_are_dropped_one_by_one() {
        let mut entries = BTreeMap::new();
        let text = r#"{"scheduledTasks":[
            {"id":"a","cronExpression":"0 9 * * *","cwd":"C:\\w","enabled":true,"future":{"x":1}},
            {"id":"b","cronExpression":{"every":"day"},"enabled":"yes"},
            {"cronExpression":"0 9 * * *"}
        ]}"#;
        assert!(merge(text, &BTreeSet::from(["a", "b"]), &mut entries).is_some());
        assert_eq!(entries.len(), 2);
        let a = &entries["a"];
        assert_eq!(a.cron.as_deref(), Some("0 9 * * *"));
        assert_eq!(a.enabled, Some(true));
        assert!(!a.odd_fields);
        let b = &entries["b"];
        assert_eq!(
            (b.cron.as_ref(), b.enabled, b.odd_fields),
            (None, None, true)
        );
    }

    #[test]
    fn a_file_of_another_shape_is_unreadable() {
        let mut entries = BTreeMap::new();
        let wanted = BTreeSet::from(["a"]);
        assert!(merge("[1,2]", &wanted, &mut entries).is_none());
        assert!(merge("{\"scheduledTasks\":{}}", &wanted, &mut entries).is_none());
        assert!(merge("not json", &wanted, &mut entries).is_none());
    }

    #[test]
    fn differing_entries_for_one_task_are_marked_ambiguous() {
        let mut entries = BTreeMap::new();
        let one = r#"{"scheduledTasks":[{"id":"a","cronExpression":"0 9 * * *"}]}"#;
        let two = r#"{"scheduledTasks":[{"id":"a","cronExpression":"0 10 * * *"}]}"#;
        let wanted = BTreeSet::from(["a"]);
        merge(one, &wanted, &mut entries);
        merge(one, &wanted, &mut entries);
        assert!(!entries["a"].ambiguous);
        merge(two, &wanted, &mut entries);
        assert!(entries["a"].ambiguous);
    }
}

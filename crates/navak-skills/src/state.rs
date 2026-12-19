//! Turning skills off and on with the agents' own settings, without deleting anything.
//!
//! - Claude Code: `skillOverrides` in a settings JSON file maps a skill name to `on`,
//!   `name-only`, `user-invocable-only` or `off`. It does not apply to plugin skills.
//! - Codex: `[[skills.config]]` entries in `config.toml`, each with exactly one selector
//!   (`path` to a `SKILL.md` or `name`) and `enabled`; the last matching entry wins.
//!
//! The edit functions take the file text and return the new text, keeping every other
//! key. JSON keeps key order, indentation and line endings; TOML keeps comments and layout
//! ([`toml_edit`]). [`read_snapshot`] and [`write_atomic`] put the result on disk only at a
//! path the caller names, and refuse when the file changed after it was read.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table};

use crate::error::{Error, Result};

/// Settings files larger than this are refused.
pub const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;
/// The Claude Code settings key.
pub const CLAUDE_OVERRIDES_KEY: &str = "skillOverrides";

/// The four states of a Claude Code skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClaudeSkillState {
    /// Listed with its description (the default).
    On,
    /// Listed by name only, without the description.
    NameOnly,
    /// Hidden from the agent, still callable as `/name`.
    UserInvocableOnly,
    /// Hidden everywhere; calling it by name is an error.
    Off,
}

impl ClaudeSkillState {
    /// The settings value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::NameOnly => "name-only",
            Self::UserInvocableOnly => "user-invocable-only",
            Self::Off => "off",
        }
    }

    /// Parses a settings value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "on" => Some(Self::On),
            "name-only" => Some(Self::NameOnly),
            "user-invocable-only" => Some(Self::UserInvocableOnly),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

fn check_key_name(name: &str) -> Result<()> {
    let refuse = |reason| Error::InvalidName {
        name: name.to_owned(),
        reason,
    };
    if name.trim().is_empty() {
        return Err(refuse("empty"));
    }
    if name.len() > 256 {
        return Err(refuse("too long"));
    }
    if name
        .chars()
        .any(|c| c.is_control() || crate::scan::is_hidden(c))
    {
        return Err(refuse("control or invisible character"));
    }
    Ok(())
}

/// Reads `skillOverrides` from a Claude Code settings file. Values the agent does not know
/// are left out. An empty text means no overrides.
///
/// # Errors
/// [`Error::Settings`] when the text is not a JSON object or `skillOverrides` is not one.
pub fn claude_overrides(text: &str) -> Result<Vec<(String, ClaudeSkillState)>> {
    let root = parse_json_object(text)?;
    match root.get(CLAUDE_OVERRIDES_KEY) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => Ok(map
            .iter()
            .filter_map(|(k, v)| {
                v.as_str()
                    .and_then(ClaudeSkillState::parse)
                    .map(|s| (k.clone(), s))
            })
            .collect()),
        Some(_) => Err(Error::Settings(format!(
            "{CLAUDE_OVERRIDES_KEY} is not an object"
        ))),
    }
}

/// The state of `name` across settings layers ordered from lowest to highest precedence
/// (user, project, local): the last layer that names it wins; `On` when none does.
pub fn claude_effective_state(
    layers: &[Vec<(String, ClaudeSkillState)>],
    name: &str,
) -> ClaudeSkillState {
    let mut state = ClaudeSkillState::On;
    for layer in layers {
        if let Some((_, s)) = layer.iter().rev().find(|(k, _)| k == name) {
            state = *s;
        }
    }
    state
}

/// Sets the state of `name` in a Claude Code settings text. `On` removes the entry (and
/// an emptied `skillOverrides`), so the file holds only what differs from the default.
/// Returns the text unchanged when it already says so.
///
/// # Errors
/// [`Error::InvalidName`] for an empty name or one with control characters,
/// [`Error::Settings`] when the text is not a JSON object.
pub fn set_claude_override(text: &str, name: &str, state: ClaudeSkillState) -> Result<String> {
    check_key_name(name)?;
    let mut root = parse_json_object(text)?;
    let current = match root.get(CLAUDE_OVERRIDES_KEY) {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => map.get(name).cloned(),
        Some(_) => {
            return Err(Error::Settings(format!(
                "{CLAUDE_OVERRIDES_KEY} is not an object"
            )));
        }
    };
    let wanted = (state != ClaudeSkillState::On).then(|| Value::String(state.as_str().into()));
    if current == wanted {
        return Ok(text.to_owned());
    }
    match wanted {
        Some(v) => {
            let entry = root
                .entry(CLAUDE_OVERRIDES_KEY)
                .or_insert_with(|| Value::Object(Map::new()));
            if entry.is_null() {
                *entry = Value::Object(Map::new());
            }
            if let Value::Object(map) = entry {
                map.insert(name.to_owned(), v);
            }
        }
        None => {
            let mut emptied = false;
            if let Some(Value::Object(map)) = root.get_mut(CLAUDE_OVERRIDES_KEY) {
                map.shift_remove(name);
                emptied = map.is_empty();
            }
            if emptied {
                root.shift_remove(CLAUDE_OVERRIDES_KEY);
            }
        }
    }
    render_json(text, &Value::Object(root))
}

fn parse_json_object(text: &str) -> Result<Map<String, Value>> {
    let trimmed = text.trim_start_matches('\u{FEFF}');
    if trimmed.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(Error::Settings("settings are not a JSON object".into())),
        Err(e) => Err(Error::Settings(format!("not valid JSON: {e}"))),
    }
}

/// Serializes `value` with the indentation, line ending and final newline of `original`.
fn render_json(original: &str, value: &Value) -> Result<String> {
    let indent = detect_indent(original);
    let crlf = original.contains("\r\n");
    let final_newline = original.is_empty() || original.ends_with('\n');
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    value
        .serialize(&mut ser)
        .map_err(|e| Error::Settings(e.to_string()))?;
    let mut out = String::from_utf8(buf).map_err(|e| Error::Settings(e.to_string()))?;
    if crlf {
        out = out.replace('\n', "\r\n");
    }
    if final_newline {
        out.push_str(if crlf { "\r\n" } else { "\n" });
    }
    if original.starts_with('\u{FEFF}') {
        out.insert(0, '\u{FEFF}');
    }
    Ok(out)
}

fn detect_indent(text: &str) -> String {
    for line in text.lines() {
        let ws: String = line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        if !ws.is_empty() && line.len() > ws.len() {
            return ws;
        }
    }
    "  ".into()
}

/// How a `[[skills.config]]` entry picks skills.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexSelector {
    /// One `SKILL.md` by path.
    Path(String),
    /// Every skill with this name.
    Name(String),
}

/// One `[[skills.config]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexSkillRule {
    /// What it applies to.
    pub selector: CodexSelector,
    /// `enabled` (an entry without it counts as enabled).
    pub enabled: bool,
}

impl CodexSkillRule {
    /// Whether this entry applies to the skill at `skill_md` named `name`.
    pub fn applies_to(&self, skill_md: &Path, name: &str) -> bool {
        match &self.selector {
            CodexSelector::Name(n) => n == name,
            CodexSelector::Path(p) => {
                let rule = normalize_path(p);
                let file = normalize_path(&skill_md.to_string_lossy());
                let dir = skill_md
                    .parent()
                    .map(|d| normalize_path(&d.to_string_lossy()));
                rule == file || Some(&rule) == dir.as_ref()
            }
        }
    }
}

fn normalize_path(p: &str) -> String {
    let s = p.replace('\\', "/");
    let s = s.trim_end_matches('/');
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_owned()
    }
}

/// Whether Codex runs the skill: the last applying entry wins; enabled when none applies.
pub fn codex_is_enabled(rules: &[CodexSkillRule], skill_md: &Path, name: &str) -> bool {
    rules
        .iter()
        .rev()
        .find(|r| r.applies_to(skill_md, name))
        .is_none_or(|r| r.enabled)
}

/// Reads the `[[skills.config]]` entries of a Codex `config.toml`. Entries without exactly
/// one selector are left out, as Codex refuses them.
///
/// # Errors
/// [`Error::Settings`] when the text is not TOML or `skills.config` has an unexpected
/// shape.
pub fn codex_rules(text: &str) -> Result<Vec<CodexSkillRule>> {
    let doc = parse_toml(text)?;
    let Some(skills) = doc.get("skills") else {
        return Ok(Vec::new());
    };
    let Some(skills) = skills.as_table_like() else {
        return Err(Error::Settings("skills is not a table".into()));
    };
    let Some(config) = skills.get("config") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    if let Some(aot) = config.as_array_of_tables() {
        for t in aot.iter() {
            if let Some(r) = rule_from(t) {
                out.push(r);
            }
        }
    } else if let Some(arr) = config.as_array() {
        for v in arr.iter() {
            if let Some(r) = v.as_inline_table().and_then(|t| rule_from(t)) {
                out.push(r);
            }
        }
    } else {
        return Err(Error::Settings("skills.config is not a list".into()));
    }
    Ok(out)
}

fn rule_from(t: &dyn toml_edit::TableLike) -> Option<CodexSkillRule> {
    let path = t.get("path").and_then(|v| v.as_str());
    let name = t.get("name").and_then(|v| v.as_str());
    let selector = match (path, name) {
        (Some(p), None) => CodexSelector::Path(p.to_owned()),
        (None, Some(n)) => CodexSelector::Name(n.to_owned()),
        _ => return None,
    };
    let enabled = t.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
    Some(CodexSkillRule { selector, enabled })
}

fn same_selector(t: &dyn toml_edit::TableLike, selector: &CodexSelector) -> bool {
    match rule_from(t) {
        Some(r) => match (&r.selector, selector) {
            (CodexSelector::Name(a), CodexSelector::Name(b)) => a == b,
            (CodexSelector::Path(a), CodexSelector::Path(b)) => {
                normalize_path(a) == normalize_path(b)
            }
            _ => false,
        },
        None => false,
    }
}

/// Sets whether Codex runs one skill (`skill_md`, `name`) through `selector`.
///
/// Entries with the same selector are removed; a new entry is added at the end only when
/// the remaining entries do not already give the wanted result. Returns the text unchanged
/// when nothing needs to change.
///
/// # Errors
/// [`Error::InvalidName`] for an empty selector, [`Error::Settings`] when the text is not
/// TOML or `skills` / `skills.config` has an unexpected shape.
pub fn set_codex_enabled(
    text: &str,
    selector: &CodexSelector,
    skill_md: &Path,
    name: &str,
    enabled: bool,
) -> Result<String> {
    match selector {
        CodexSelector::Path(p) | CodexSelector::Name(p) => check_key_name(p)?,
    }
    let before = codex_rules(text)?;
    if codex_is_enabled(&before, skill_md, name) == enabled
        && !before
            .iter()
            .any(|r| r.selector == *selector && r.enabled != enabled)
    {
        return Ok(text.to_owned());
    }
    let mut doc = parse_toml(text)?;
    if doc.get("skills").is_none() {
        let mut t = Table::new();
        t.set_implicit(true);
        doc.insert("skills", Item::Table(t));
    }
    {
        let config = config_mut(&mut doc)?;
        if let Some(aot) = config.as_array_of_tables_mut() {
            aot.retain(|t| !same_selector(t, selector));
        } else if let Some(arr) = config.as_array_mut() {
            arr.retain(|v| {
                !v.as_inline_table()
                    .is_some_and(|t| same_selector(t, selector))
            });
        } else {
            return Err(Error::Settings("skills.config is not a list".into()));
        }
    }
    let remaining = codex_rules(&doc.to_string())?;
    if codex_is_enabled(&remaining, skill_md, name) != enabled {
        let (key, value) = match selector {
            CodexSelector::Path(p) => ("path", p.as_str()),
            CodexSelector::Name(n) => ("name", n.as_str()),
        };
        let config = config_mut(&mut doc)?;
        if let Some(aot) = config.as_array_of_tables_mut() {
            let mut t = Table::new();
            t.insert(key, toml_edit::value(value));
            t.insert("enabled", toml_edit::value(enabled));
            aot.push(t);
        } else if let Some(arr) = config.as_array_mut() {
            let mut t = InlineTable::new();
            t.insert(key, value.into());
            t.insert("enabled", enabled.into());
            arr.push(t);
        }
    }
    Ok(keep_encoding(text, doc.to_string()))
}

/// Gives TOML written by `toml_edit` the byte order mark and CRLF line ends of the original.
fn keep_encoding(original: &str, mut out: String) -> String {
    if original.contains("\r\n") {
        out = out.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    if original.starts_with('\u{FEFF}') && !out.starts_with('\u{FEFF}') {
        out.insert(0, '\u{FEFF}');
    }
    out
}

fn config_mut(doc: &mut DocumentMut) -> Result<&mut Item> {
    let inline = doc.get("skills").is_some_and(Item::is_inline_table);
    let Some(skills) = doc.get_mut("skills").and_then(|s| s.as_table_like_mut()) else {
        return Err(Error::Settings("skills is not a table".into()));
    };
    if skills.get("config").is_none() {
        let empty = if inline {
            Item::Value(toml_edit::Array::new().into())
        } else {
            Item::ArrayOfTables(ArrayOfTables::new())
        };
        skills.insert("config", empty);
    }
    skills
        .get_mut("config")
        .ok_or_else(|| Error::Settings("skills.config is missing".into()))
}

fn parse_toml(text: &str) -> Result<DocumentMut> {
    text.trim_start_matches('\u{FEFF}')
        .parse::<DocumentMut>()
        .map_err(|e| Error::Settings(format!("not valid TOML: {e}")))
}

/// A settings file as it was read, to write back only if nobody changed it meanwhile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    /// The file.
    pub path: PathBuf,
    /// Its text; empty when it did not exist.
    pub text: String,
    /// Whether it existed.
    pub existed: bool,
}

/// Reads a settings file; a missing file reads as empty.
///
/// # Errors
/// [`Error::Io`] when it cannot be read, [`Error::Limit`] past [`MAX_SETTINGS_BYTES`],
/// [`Error::Settings`] when it is not UTF-8.
pub fn read_snapshot(path: &Path) -> Result<FileSnapshot> {
    match read_current(path)? {
        Some(text) => Ok(FileSnapshot {
            path: path.to_path_buf(),
            text,
            existed: true,
        }),
        None => Ok(FileSnapshot {
            path: path.to_path_buf(),
            text: String::new(),
            existed: false,
        }),
    }
}

fn read_current(path: &Path) -> Result<Option<String>> {
    let bytes = match crate::skill::read_limited(path, MAX_SETTINGS_BYTES) {
        Ok(Some(b)) => b,
        Ok(None) => return Err(Error::Limit(format!("{} is too large", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io(path, e)),
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| Error::Settings(format!("{} is not UTF-8", path.display())))
}

/// Writes `new_text` to the snapshot's path through a temporary file in the same folder
/// and a rename, so a reader sees the old or the new file, never half of one. Creates the
/// folder when missing. Does nothing when the text is unchanged. The file is compared with
/// the snapshot before writing and again right before the rename.
///
/// A settings file that is a symbolic link is refused here, because the rename would
/// replace the link with a plain file; [`write_atomic_in`] writes through such a link.
///
/// # Errors
/// [`Error::Conflict`] when the file changed since [`read_snapshot`];
/// [`Error::LinkedFile`] when the path is a link; [`Error::Io`] when writing fails (the
/// old file then stays as it was).
pub fn write_atomic(snapshot: &FileSnapshot, new_text: &str) -> Result<()> {
    write_impl(snapshot, new_text, None)
}

/// [`write_atomic`] that writes through a settings file which is a symbolic link, into the
/// file it points to, when that file is inside `home` (for example the user's home folder
/// with dotfiles linked from a repository there). The link itself stays.
///
/// # Errors
/// As [`write_atomic`]; [`Error::LinkedFile`] when the link is broken or points outside
/// `home`.
pub fn write_atomic_in(snapshot: &FileSnapshot, new_text: &str, home: &Path) -> Result<()> {
    write_impl(snapshot, new_text, Some(home))
}

fn write_impl(snapshot: &FileSnapshot, new_text: &str, home: Option<&Path>) -> Result<()> {
    let path = resolve_link(&snapshot.path, home)?;
    ensure_unchanged(&path, snapshot)?;
    if snapshot.existed && snapshot.text == new_text {
        return Ok(());
    }
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    std::fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".navak-tmp-")
        .tempfile_in(&dir)
        .map_err(|e| Error::io(&dir, e))?;
    tmp.write_all(new_text.as_bytes())
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| Error::io(tmp.path(), e))?;
    if snapshot.existed {
        // Checked again right before the rename, to keep the window for a lost change as
        // small as the file system allows.
        ensure_unchanged(&path, snapshot)?;
        tmp.persist(&path).map_err(|e| Error::io(&path, e.error))?;
    } else {
        tmp.persist_noclobber(&path).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                Error::Conflict(path.clone())
            } else {
                Error::io(&path, e.error)
            }
        })?;
    }
    Ok(())
}

/// The file to write: `path` itself, or the target of a link at `path` when `home` allows
/// it.
fn resolve_link(path: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let is_link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    if !is_link {
        return Ok(path.to_path_buf());
    }
    let Some(home) = home else {
        return Err(Error::LinkedFile {
            path: path.to_path_buf(),
            reason: "the settings file is a link; writing would replace it with a plain file",
        });
    };
    let refuse = |reason| Error::LinkedFile {
        path: path.to_path_buf(),
        reason,
    };
    let target = std::fs::canonicalize(path).map_err(|_| refuse("the link is broken"))?;
    let home = std::fs::canonicalize(home).map_err(|_| refuse("the home folder is missing"))?;
    if !target.starts_with(&home) {
        return Err(refuse("the link points outside the home folder"));
    }
    if std::fs::symlink_metadata(&target).is_ok_and(|m| !m.is_file()) {
        return Err(refuse("the link does not point to a file"));
    }
    Ok(target)
}

fn ensure_unchanged(path: &Path, snapshot: &FileSnapshot) -> Result<()> {
    let current = read_current(path)?;
    let unchanged = match (&current, snapshot.existed) {
        (None, false) => true,
        (Some(t), true) => *t == snapshot.text,
        _ => false,
    };
    if unchanged {
        Ok(())
    } else {
        Err(Error::Conflict(snapshot.path.clone()))
    }
}

//! The card that creates or changes a tool rule, without GPUI: the fields
//! as typed, their checks, the rule file read back into fields and written
//! out for `rules.save`, and the engine's refusal put next to its field.
//!
//! The card edits what a person reads in a rule: the action, what it
//! catches, its pattern, its scope, the note and the examples. Anything
//! else a rule carries (`args`, `expires`, `source`) is kept as it was and
//! written back unchanged. The examples are required on both sides: a rule
//! whose "must match" and "must not match" were never written cannot be
//! checked when it loads.
//!
//! An example is one line. A plain line is a command (or a path, for a path
//! rule); for an MCP rule `server/tool` is a call of that tool; a line that
//! starts with `{` is a TOML inline table (`{ command = "ls", shell =
//! "powershell" }`), and one that starts with `"` a quoted TOML string.

use toml::{Table, Value};

/// Longest rule id the engine takes.
pub const MAX_ID_LEN: usize = 64;

/// Longest note the engine takes, in characters.
pub const MAX_NOTE_CHARS: usize = 500;

/// A text field of the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    /// The rule's id.
    Id,
    /// What the rule is about: a tool name, `server/tool`, or a class.
    Target,
    /// The command or path pattern.
    Pattern,
    /// The project folder or the session id of the scope.
    ScopeValue,
    /// Why the rule exists.
    Note,
    /// Calls the rule must catch, one per line.
    Match,
    /// Calls the rule must leave alone, one per line.
    NotMatch,
}

/// What a rule does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleAction {
    /// Runs without asking.
    Allow,
    /// Always asks, once at a time.
    Ask,
    /// Refused.
    Deny,
}

impl RuleAction {
    /// The word of the rule file.
    pub fn word(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    /// The action of a word of the rule file.
    pub fn of(word: &str) -> Option<Self> {
        match word {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Allow => Self::Ask,
            Self::Ask => Self::Deny,
            Self::Deny => Self::Allow,
        }
    }
}

/// What kind of thing a rule is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    /// A tool of the agent by name: `Bash`, `Write`, `WebFetch`.
    Tool,
    /// An MCP tool: `server/tool`, with `*` allowed.
    Mcp,
    /// A class of commands from the outbox's classifier: `git_push`, `outward`.
    Class,
}

impl TargetKind {
    fn key(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Mcp => "mcp",
            Self::Class => "class",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Tool => Self::Mcp,
            Self::Mcp => Self::Class,
            Self::Class => Self::Tool,
        }
    }
}

/// What a rule matches in the call's arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatternKind {
    /// Every call of the target.
    None,
    /// The command, by its first words (or exactly).
    Command,
    /// The file path, by a glob.
    Path,
    /// A pattern on named arguments, kept as it was in the file.
    Args,
}

/// Where a rule applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    /// Everywhere.
    All,
    /// Calls of Claude Code.
    Claude,
    /// Calls of Codex.
    Codex,
    /// One project folder.
    Project,
    /// One session.
    Session,
}

impl ScopeKind {
    fn next(self) -> Self {
        match self {
            Self::All => Self::Claude,
            Self::Claude => Self::Codex,
            Self::Codex => Self::Project,
            Self::Project => Self::Session,
            Self::Session => Self::All,
        }
    }

    /// Whether the scope needs a folder or a session id.
    pub fn takes_value(self) -> bool {
        matches!(self, Self::Project | Self::Session)
    }
}

/// A choice of the card switched by a key or a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Allow, ask, deny.
    Action,
    /// Tool, MCP, class.
    Target,
    /// None, command, path.
    Pattern,
    /// The command must match whole.
    Exact,
    /// Everywhere, an agent, a project, a session.
    Scope,
}

/// What is wrong with a field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldProblem {
    /// Required and empty.
    Empty,
    /// Not made of `a-z`, `0-9`, `-`, `_`, or longer than [`MAX_ID_LEN`].
    BadId,
    /// Longer than the engine keeps: at most this many characters.
    TooLong(usize),
    /// An MCP target is `server/tool`.
    NotServerTool,
    /// Example line `line` (from 1) is not valid TOML.
    BadExample(usize),
    /// The engine refused the rule for this field, in its own words.
    Engine(String),
}

/// The card's fields. See the module documentation.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleForm {
    /// The id of the rule being changed; `None` for a new rule. The id of a
    /// rule in the file is not changed from the card: saving under another
    /// id would leave the old rule in place.
    pub editing: Option<String>,
    /// The rule's id.
    pub id: String,
    /// What it does.
    pub action: RuleAction,
    /// What kind of thing it is about.
    pub target_kind: TargetKind,
    /// The tool, `server/tool` or class.
    pub target: String,
    /// What it matches in the arguments.
    pub pattern_kind: PatternKind,
    /// The command or path pattern.
    pub pattern: String,
    /// A command pattern matches the whole command, not its first words.
    pub exact: bool,
    /// Where it applies.
    pub scope_kind: ScopeKind,
    /// The folder or session of the scope.
    pub scope_value: String,
    /// Why the rule exists.
    pub note: String,
    /// Calls it must catch, one per line.
    pub matches: String,
    /// Calls it must leave alone, one per line.
    pub not_matches: String,
    /// Fields the card does not edit, kept as they were.
    kept: Table,
    /// A save was tried: problems of empty fields show from now on.
    pub tried: bool,
    /// The engine's refusal of the last save, with the field it is about
    /// when it names one.
    pub refused: Option<(Option<Field>, String)>,
    /// The rule was broken and could not be read whole: the card starts
    /// from what could be read.
    pub partial: bool,
}

impl RuleForm {
    /// An empty card for a new rule: ask before `Bash` commands, everywhere.
    pub fn new() -> Self {
        Self {
            editing: None,
            id: String::new(),
            action: RuleAction::Ask,
            target_kind: TargetKind::Tool,
            target: "Bash".to_owned(),
            pattern_kind: PatternKind::Command,
            pattern: String::new(),
            exact: false,
            scope_kind: ScopeKind::All,
            scope_value: String::new(),
            note: String::new(),
            matches: String::new(),
            not_matches: String::new(),
            kept: Table::new(),
            tried: false,
            refused: None,
            partial: false,
        }
    }

    /// The card of a rule of the owner's file (`RuleInfo::text`: `version =
    /// 1` and one `[[rule]]`). A text that cannot be read gives a card with
    /// `id` only, marked [`Self::partial`].
    pub fn from_text(id: Option<&str>, text: &str) -> Self {
        let mut form = Self::new();
        form.editing = id.map(str::to_owned);
        form.id = id.unwrap_or_default().to_owned();
        let rule = text
            .parse::<Table>()
            .ok()
            .and_then(|mut file| match file.remove("rule") {
                Some(Value::Array(rules)) if rules.len() == 1 => rules.into_iter().next(),
                _ => None,
            })
            .and_then(|rule| match rule {
                Value::Table(table) => Some(table),
                _ => None,
            });
        let Some(rule) = rule else {
            form.partial = true;
            form.target = String::new();
            return form;
        };
        if form.read_rule(rule).is_err() {
            form.partial = true;
        }
        form
    }

    /// Fills the card from one rule table; an error marks what could not be
    /// read (the rest is filled).
    fn read_rule(&mut self, mut rule: Table) -> Result<(), ()> {
        let mut whole = true;
        if let Some(id) = take_str(&mut rule, "id", &mut whole) {
            if self.editing.is_none() {
                self.editing = Some(id.clone());
            }
            self.id = id;
        }
        match take_str(&mut rule, "action", &mut whole)
            .as_deref()
            .map(RuleAction::of)
        {
            Some(Some(action)) => self.action = action,
            Some(None) => whole = false,
            None => {}
        }
        self.target = String::new();
        for kind in [TargetKind::Tool, TargetKind::Mcp, TargetKind::Class] {
            if let Some(target) = take_str(&mut rule, kind.key(), &mut whole) {
                self.target_kind = kind;
                self.target = target;
            }
        }
        self.pattern_kind = PatternKind::None;
        if let Some(command) = take_str(&mut rule, "command", &mut whole) {
            self.pattern_kind = PatternKind::Command;
            self.pattern = command;
        } else if let Some(path) = take_str(&mut rule, "path", &mut whole) {
            self.pattern_kind = PatternKind::Path;
            self.pattern = path;
        } else if let Some(args) = rule.remove("args") {
            self.pattern_kind = PatternKind::Args;
            self.kept.insert("args".to_owned(), args);
        }
        match rule.remove("exact") {
            Some(Value::Boolean(exact)) => self.exact = exact,
            Some(_) => whole = false,
            None => {}
        }
        match rule.remove("scope") {
            None => {}
            Some(Value::String(word)) if word == "all" => self.scope_kind = ScopeKind::All,
            Some(Value::Table(scope)) => {
                let text = |key: &str| scope.get(key).and_then(Value::as_str);
                if let Some(agent) = text("agent") {
                    match agent {
                        "claude" => self.scope_kind = ScopeKind::Claude,
                        "codex" => self.scope_kind = ScopeKind::Codex,
                        _ => whole = false,
                    }
                } else if let Some(project) = text("project") {
                    self.scope_kind = ScopeKind::Project;
                    self.scope_value = project.to_owned();
                } else if let Some(session) = text("session") {
                    self.scope_kind = ScopeKind::Session;
                    self.scope_value = session.to_owned();
                } else {
                    whole = false;
                }
            }
            Some(_) => whole = false,
        }
        if let Some(note) = take_str(&mut rule, "note", &mut whole) {
            self.note = note;
        }
        let mcp = self.target_kind == TargetKind::Mcp;
        match rule.remove("match") {
            Some(Value::Array(examples)) => self.matches = example_lines(&examples, mcp),
            Some(_) => whole = false,
            None => {}
        }
        match rule.remove("not_match") {
            Some(Value::Array(examples)) => self.not_matches = example_lines(&examples, mcp),
            Some(_) => whole = false,
            None => {}
        }
        // `expires`, `source` and anything newer than this card: kept.
        self.kept.extend(rule);
        if whole { Ok(()) } else { Err(()) }
    }

    /// Text of `field`.
    pub fn get(&self, field: Field) -> &str {
        match field {
            Field::Id => &self.id,
            Field::Target => &self.target,
            Field::Pattern => &self.pattern,
            Field::ScopeValue => &self.scope_value,
            Field::Note => &self.note,
            Field::Match => &self.matches,
            Field::NotMatch => &self.not_matches,
        }
    }

    /// Sets `field` as typed. The engine's refusal of that field is
    /// cleared: it was about the old text.
    pub fn set(&mut self, field: Field, text: &str) {
        let slot = match field {
            Field::Id => {
                if self.editing.is_some() {
                    return;
                }
                &mut self.id
            }
            Field::Target => &mut self.target,
            Field::Pattern => &mut self.pattern,
            Field::ScopeValue => &mut self.scope_value,
            Field::Note => &mut self.note,
            Field::Match => &mut self.matches,
            Field::NotMatch => &mut self.not_matches,
        };
        if slot == text {
            return;
        }
        text.clone_into(slot);
        if self
            .refused
            .as_ref()
            .is_some_and(|(at, _)| at.is_none_or(|at| at == field))
        {
            self.refused = None;
        }
    }

    /// Switches a choice to its next value.
    pub fn cycle(&mut self, choice: Choice) {
        match choice {
            Choice::Action => self.action = self.action.next(),
            Choice::Target => self.target_kind = self.target_kind.next(),
            Choice::Pattern => {
                // Arguments kept from the file are not made here: from them
                // the cycle goes on to no pattern, and the kept ones are
                // dropped.
                self.kept.remove("args");
                self.pattern_kind = match self.pattern_kind {
                    PatternKind::None => PatternKind::Command,
                    PatternKind::Command => PatternKind::Path,
                    PatternKind::Path | PatternKind::Args => PatternKind::None,
                };
            }
            Choice::Exact => self.exact = !self.exact,
            Choice::Scope => self.scope_kind = self.scope_kind.next(),
        }
        if self.refused.as_ref().is_some_and(|(at, _)| at.is_none()) {
            self.refused = None;
        }
    }

    /// The names of the fields kept from the file as they were.
    pub fn kept_fields(&self) -> Vec<String> {
        self.kept.keys().cloned().collect()
    }

    /// Until when the rule acts, as the file writes it.
    pub fn expires(&self) -> Option<String> {
        self.kept.get("expires").map(ToString::to_string)
    }

    /// Whether the id is one the card can no longer change.
    pub fn id_locked(&self) -> bool {
        self.editing.is_some()
    }

    /// What is wrong with `field` now, before anything is sent. Empty
    /// required fields count only once a save was tried.
    pub fn problem(&self, field: Field) -> Option<FieldProblem> {
        let text = self.get(field).trim();
        let empty = text.is_empty();
        let problem = match field {
            Field::Id if empty => Some(FieldProblem::Empty),
            Field::Id if !valid_id(text) => Some(FieldProblem::BadId),
            Field::Target if empty => Some(FieldProblem::Empty),
            Field::Target
                if self.target_kind == TargetKind::Mcp
                    && text
                        .split_once('/')
                        .is_none_or(|(s, t)| s.is_empty() || t.is_empty()) =>
            {
                Some(FieldProblem::NotServerTool)
            }
            Field::Pattern
                if empty
                    && matches!(self.pattern_kind, PatternKind::Command | PatternKind::Path) =>
            {
                Some(FieldProblem::Empty)
            }
            Field::ScopeValue if empty && self.scope_kind.takes_value() => {
                Some(FieldProblem::Empty)
            }
            Field::Note if self.note.chars().count() > MAX_NOTE_CHARS => {
                Some(FieldProblem::TooLong(MAX_NOTE_CHARS))
            }
            Field::Match | Field::NotMatch => {
                let mcp = self.target_kind == TargetKind::Mcp;
                match parse_examples(self.get(field), mcp) {
                    Err(line) => Some(FieldProblem::BadExample(line)),
                    Ok(list) if list.is_empty() => Some(FieldProblem::Empty),
                    Ok(_) => None,
                }
            }
            _ => None,
        };
        match problem {
            Some(FieldProblem::Empty) if !self.tried => None,
            other => other,
        }
    }

    /// The problem the card shows under `field`: its own, or the engine's.
    pub fn shown_problem(&self, field: Field) -> Option<FieldProblem> {
        self.problem(field).or_else(|| {
            self.refused
                .as_ref()
                .filter(|(at, _)| *at == Some(field))
                .map(|(_, why)| FieldProblem::Engine(why.clone()))
        })
    }

    /// The engine's refusal that names no field of the card.
    pub fn general_refusal(&self) -> Option<&str> {
        self.refused
            .as_ref()
            .filter(|(at, _)| at.is_none())
            .map(|(_, why)| why.as_str())
    }

    /// The fields of the card, in their order.
    pub const FIELDS: [Field; 7] = [
        Field::Id,
        Field::Target,
        Field::Pattern,
        Field::ScopeValue,
        Field::Note,
        Field::Match,
        Field::NotMatch,
    ];

    /// The rule file `rules.save` takes, or the fields that hold it back.
    ///
    /// # Errors
    /// Each field with a problem, in the card's order.
    pub fn to_text(&mut self) -> Result<String, Vec<(Field, FieldProblem)>> {
        self.tried = true;
        let problems: Vec<(Field, FieldProblem)> = Self::FIELDS
            .iter()
            .filter_map(|field| self.problem(*field).map(|problem| (*field, problem)))
            .collect();
        if !problems.is_empty() {
            return Err(problems);
        }
        let mcp = self.target_kind == TargetKind::Mcp;
        let examples = |text: &str| parse_examples(text, mcp).unwrap_or_default();
        let mut rule = Table::new();
        rule.insert("id".to_owned(), Value::String(self.id.trim().to_owned()));
        rule.insert(
            "action".to_owned(),
            Value::String(self.action.word().to_owned()),
        );
        rule.insert(
            self.target_kind.key().to_owned(),
            Value::String(self.target.trim().to_owned()),
        );
        match self.pattern_kind {
            PatternKind::None | PatternKind::Args => {}
            PatternKind::Command => {
                rule.insert(
                    "command".to_owned(),
                    Value::String(self.pattern.trim().to_owned()),
                );
                if self.exact {
                    rule.insert("exact".to_owned(), Value::Boolean(true));
                }
            }
            PatternKind::Path => {
                rule.insert(
                    "path".to_owned(),
                    Value::String(self.pattern.trim().to_owned()),
                );
            }
        }
        let scope = |key: &str, value: &str| {
            let mut table = Table::new();
            table.insert(key.to_owned(), Value::String(value.to_owned()));
            Value::Table(table)
        };
        let scope = match self.scope_kind {
            ScopeKind::All => Value::String("all".to_owned()),
            ScopeKind::Claude => scope("agent", "claude"),
            ScopeKind::Codex => scope("agent", "codex"),
            ScopeKind::Project => scope("project", self.scope_value.trim()),
            ScopeKind::Session => scope("session", self.scope_value.trim()),
        };
        rule.insert("scope".to_owned(), scope);
        let note = self.note.trim();
        if !note.is_empty() {
            rule.insert("note".to_owned(), Value::String(note.to_owned()));
        }
        rule.insert("match".to_owned(), Value::Array(examples(&self.matches)));
        rule.insert(
            "not_match".to_owned(),
            Value::Array(examples(&self.not_matches)),
        );
        for (key, value) in &self.kept {
            rule.entry(key.clone()).or_insert_with(|| value.clone());
        }
        let mut file = Table::new();
        file.insert("version".to_owned(), Value::Integer(1));
        file.insert("rule".to_owned(), Value::Array(vec![Value::Table(rule)]));
        toml::to_string(&file).map_err(|_| vec![(Field::Id, FieldProblem::BadId)])
    }

    /// The engine refused the rule (`bad_request`): its words go next to the
    /// field they are about, or over the card when they name none.
    pub fn engine_refused(&mut self, why: &str) {
        self.refused = Some((field_of_refusal(why), why.to_owned()));
    }
}

impl Default for RuleForm {
    fn default() -> Self {
        Self::new()
    }
}

/// The text under `key`, taken out of `rule`; a value that is not text
/// clears `whole`.
fn take_str(rule: &mut Table, key: &str, whole: &mut bool) -> Option<String> {
    match rule.remove(key) {
        Some(Value::String(text)) => Some(text),
        Some(_) => {
            *whole = false;
            None
        }
        None => None,
    }
}

/// Whether `id` is one the engine takes: `a-z`, `0-9`, `-`, `_`, at most
/// [`MAX_ID_LEN`].
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The field a refusal of the engine is about, from its words: the engine
/// names the list of a failing example (`` `match` ``, `` `not_match` ``),
/// the id, the scope, or what a rule must name.
pub fn field_of_refusal(why: &str) -> Option<Field> {
    let lower = why.to_lowercase();
    // "rule `my-id`: …": the id itself may hold any of the words below.
    let lower = match lower
        .strip_prefix("rule `")
        .and_then(|rest| rest.split_once("`:"))
    {
        Some((_, rest)) => rest.to_owned(),
        None => lower,
    };
    if lower.contains("does not follow the format") {
        None
    } else if lower.contains("not_match") {
        Some(Field::NotMatch)
    } else if lower.contains("`match`") || lower.contains("example") {
        Some(Field::Match)
    } else if lower.contains("rule id") || lower.contains(" id ") {
        Some(Field::Id)
    } else if lower.contains("scope") || lower.contains("project") || lower.contains("session") {
        Some(Field::ScopeValue)
    } else if lower.contains("command") || lower.contains("path") || lower.contains("pattern") {
        Some(Field::Pattern)
    } else if lower.contains("tool") || lower.contains("class") || lower.contains("mcp") {
        Some(Field::Target)
    } else if lower.contains("note") {
        Some(Field::Note)
    } else {
        None
    }
}

/// The examples of a field, one per non-empty line; the number (from 1) of
/// the first line that cannot be read.
///
/// # Errors
/// The line, counting from 1, that is not valid TOML.
pub fn parse_examples(text: &str, mcp: bool) -> Result<Vec<Value>, usize> {
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value = if line.starts_with('{') || line.starts_with('"') {
            format!("v = {line}")
                .parse::<Table>()
                .ok()
                .and_then(|mut table| table.remove("v"))
                .ok_or(index + 1)?
        } else if mcp {
            let (server, tool) = line.split_once('/').ok_or(index + 1)?;
            let mut call = Table::new();
            call.insert("server".to_owned(), Value::String(server.trim().to_owned()));
            call.insert("tool".to_owned(), Value::String(tool.trim().to_owned()));
            Value::Table(call)
        } else {
            Value::String(line.to_owned())
        };
        out.push(value);
    }
    Ok(out)
}

/// The examples of a rule as the card's lines.
fn example_lines(examples: &[Value], mcp: bool) -> String {
    examples
        .iter()
        .map(|example| example_line(example, mcp))
        .collect::<Vec<_>>()
        .join("\n")
}

fn example_line(example: &Value, mcp: bool) -> String {
    match example {
        Value::String(text)
            if !text.contains('\n')
                && !text.trim().is_empty()
                && text.trim() == text
                && !text.starts_with('{')
                && !text.starts_with('"')
                && !(mcp && text.contains('/')) =>
        {
            text.clone()
        }
        Value::Table(call) if mcp && call.len() == 2 => {
            match (
                call.get("server").and_then(Value::as_str),
                call.get("tool").and_then(Value::as_str),
            ) {
                (Some(server), Some(tool))
                    if !server.contains('/') && !server.contains('\n') && !tool.contains('\n') =>
                {
                    format!("{server}/{tool}")
                }
                _ => inline(example),
            }
        }
        other => inline(other),
    }
}

/// A value as TOML on one line.
pub fn inline(value: &Value) -> String {
    match value {
        Value::Table(table) => {
            let fields: Vec<String> = table
                .iter()
                .map(|(key, value)| format!("{} = {}", key_text(key), inline(value)))
                .collect();
            if fields.is_empty() {
                "{}".to_owned()
            } else {
                format!("{{ {} }}", fields.join(", "))
            }
        }
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(inline).collect();
            format!("[{}]", items.join(", "))
        }
        Value::String(text) => quoted(text),
        other => other.to_string(),
    }
}

fn key_text(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_owned()
    } else {
        quoted(key)
    }
}

/// A basic TOML string: quotes, backslashes and control characters escaped.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04X}", u32::from(ch))),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

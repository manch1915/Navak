//! Tool rules: what an agent may do without asking, what it asks about and what is denied.
//!
//! A [`PolicyRule`] names a target (a tool of the agent, an MCP tool, or a class of outward
//! action from the classifiers), optionally a pattern on the arguments, a scope, where it
//! came from, an expiry and a note. [`decide`] collects every rule that applies and takes
//! the strictest action, `deny > ask > allow`, whatever the order of the rules and their
//! scopes. Three limits hold whatever the rules say:
//!
//! - An outward action (push, pull request, publish, deploy, message, post, comment) is
//!   never allowed by a rule: at most it is asked about, and it goes to the Outbox.
//! - Nothing that applies means ask; a command that could not be read is asked about.
//! - A compound command is decided by its strictest part.
//!
//! [`remember`] turns one request from a confirmation card into the narrowest rule that
//! covers it, and refuses to allow outward or unreadable actions.

use std::fmt;

use serde_json::{Map, Value};

use crate::mcp_rules::{glob, normalize as normalize_name, normalize_pattern, strip_client_prefix};
use crate::policy_file::PolicyExample;
use crate::policy_match::{ArgPattern, CommandPattern, NormPath, fields_match, normalize_path};
use crate::{Class, CommandWords, McpCall, Verdict};

/// What a rule does with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    /// Runs without asking.
    Allow,
    /// Waits for the owner's decision.
    Ask,
    /// Never runs.
    Deny,
}

impl Action {
    /// The name used in rule files.
    pub fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

/// Where a rule applies.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Everywhere.
    All,
    /// Sessions of one agent CLI: `claude`, `codex`.
    Agent(String),
    /// Sessions in one project folder, compared after path normalization.
    Project(String),
    /// One session, by its id.
    Session(String),
}

impl Scope {
    /// Narrower scopes first, for choosing which of several equal rules to name.
    fn rank(&self) -> u8 {
        match self {
            Self::Session(_) => 0,
            Self::Project(_) => 1,
            Self::Agent(_) => 2,
            Self::All => 3,
        }
    }

    fn applies(&self, context: &Context<'_>) -> bool {
        match self {
            Self::All => true,
            Self::Agent(agent) => context.agent.eq_ignore_ascii_case(agent),
            Self::Project(project) => context.project.is_some_and(|p| {
                matches!(
                    (normalize_path(p, None), normalize_path(project, None)),
                    (
                        NormPath::Known { absolute: Some(a), .. },
                        NormPath::Known { absolute: Some(b), .. },
                    ) if a.trim_end_matches('/') == b.trim_end_matches('/')
                )
            }),
            Self::Session(session) => context.session == Some(session.as_str()),
        }
    }
}

/// Where a rule came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// Shipped with Navak.
    Builtin,
    /// Written by the owner.
    Owner,
    /// Saved with "remember" on a confirmation card.
    Remembered,
}

impl Source {
    /// The name used in rule files.
    pub fn name(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Owner => "owner",
            Self::Remembered => "remembered",
        }
    }
}

/// What a rule is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ToolTarget {
    /// A tool of the agent, by its canonical name (see [`canonical_tool`]): `bash`, `edit`,
    /// `write`, `read`, `webfetch`, ...
    Tool(String),
    /// An MCP tool: globs on the server name and on the normalized tool name.
    Mcp {
        /// Server name pattern.
        server: String,
        /// Tool name pattern.
        tool: String,
    },
    /// A class from the classifiers by its name (`git_push`, `safe`, `unknown`), or
    /// `outward` for every outward class.
    Class(String),
}

/// One tool rule.
#[derive(Debug, Clone, PartialEq)]
pub struct PolicyRule {
    /// Unique id: `a-z`, `0-9`, `-`, `_`.
    pub id: String,
    /// What the rule does.
    pub action: Action,
    /// What it is about.
    pub target: ToolTarget,
    /// Which arguments it is about; none means any.
    pub pattern: Option<ArgPattern>,
    /// Where it applies.
    pub scope: Scope,
    /// Where it came from.
    pub source: Source,
    /// Unix seconds after which the rule no longer applies.
    pub expires_at: Option<i64>,
    /// The owner's note, shown in explanations.
    pub note: Option<String>,
    /// Requests the rule must apply to; run when the rule is loaded.
    pub matches: Vec<PolicyExample>,
    /// Requests the rule must not apply to; run when the rule is loaded.
    pub not_match: Vec<PolicyExample>,
}

/// The canonical name of an agent tool: Claude Code and Codex names for the same thing are
/// one name, compared in any case.
pub fn canonical_tool(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    let canonical = match lower.as_str() {
        "bash" | "shell" | "powershell" | "local_shell" | "exec_command" | "shell_command"
        | "unified_exec" => "bash",
        "edit" | "multiedit" | "apply_patch" | "str_replace_editor" => "edit",
        "web_fetch" | "webfetch" => "webfetch",
        "web_search" | "websearch" => "websearch",
        other => other,
    };
    canonical.to_owned()
}

/// Tools whose argument is a path.
pub(crate) fn is_path_tool(canonical: &str) -> bool {
    matches!(
        canonical,
        "read" | "edit" | "write" | "notebookedit" | "glob" | "grep" | "ls"
    )
}

/// Who asks, where and when.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// The agent CLI: `claude`, `codex`.
    pub agent: &'a str,
    /// The project folder, absolute.
    pub project: Option<&'a str>,
    /// The session id.
    pub session: Option<&'a str>,
    /// Now, in Unix seconds.
    pub now: i64,
}

/// What is asked for.
#[derive(Debug, Clone, Copy)]
pub enum Subject<'a> {
    /// A shell command, already classified.
    Command {
        /// The tool that runs it (`Bash`, `shell`, ...).
        tool: &'a str,
        /// The classifier's verdict for the command line.
        verdict: &'a Verdict,
    },
    /// A tool that works on a path: `Read`, `Edit`, `Write`.
    Path {
        /// The tool.
        tool: &'a str,
        /// The path as the agent gave it.
        path: &'a str,
    },
    /// Any other tool of the agent.
    Tool {
        /// The tool.
        tool: &'a str,
        /// Its arguments.
        arguments: Option<&'a Map<String, Value>>,
        /// Its class, if a classifier gave one.
        class: Option<&'a Class>,
    },
    /// An MCP tool call, already classified.
    Mcp {
        /// The call.
        call: McpCall<'a>,
        /// The class the MCP classifier gave it.
        class: &'a Class,
    },
}

/// One request to decide.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// Who asks, where and when.
    pub context: Context<'a>,
    /// What is asked for.
    pub subject: Subject<'a>,
}

/// The rule a decision rests on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRef {
    /// The rule id.
    pub id: String,
    /// The rule's own action.
    pub action: Action,
    /// Where it applies.
    pub scope: Scope,
    /// Where it came from.
    pub source: Source,
    /// The owner's note.
    pub note: Option<String>,
}

/// Why a decision came out as it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// The rule in [`Decision::rule`] gave the action.
    Rule,
    /// No rule applies.
    NoRule,
    /// No rule applies and the action could not be read with certainty.
    Unknown,
    /// A rule allows it, but it is an outward action of this class: it is asked about.
    Outward(Class),
}

/// The decision for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// What happens.
    pub action: Action,
    /// The rule it rests on.
    pub rule: Option<RuleRef>,
    /// Why.
    pub reason: Reason,
    /// For a command, the index of the part that decided it.
    pub part: Option<usize>,
}

/// One thing to decide: a part of a command, or the whole call.
struct Unit<'a> {
    tool: Option<String>,
    mcp: Option<(String, String)>,
    class: Option<&'a Class>,
    command: Option<&'a CommandWords>,
    path: Option<NormPath>,
    arguments: Option<&'a Map<String, Value>>,
    /// A command part with no program could not be read.
    unreadable: bool,
}

impl PolicyRule {
    /// Whether this rule allows calls to the MCP server `server` by naming it: an allow rule
    /// whose server pattern matches the name, other than the bare `*` that names no server in
    /// particular. Such a rule binds to the name only, not to the program behind it, so a
    /// change of that program must not carry it over unnoticed.
    pub fn allows_mcp_server_by_name(&self, server: &str) -> bool {
        self.action == Action::Allow
            && matches!(&self.target, ToolTarget::Mcp { server: pattern, .. }
                if pattern != "*" && glob(pattern, &normalize_name(server)))
    }

    pub(crate) fn active(&self, context: &Context<'_>) -> bool {
        self.expires_at.is_none_or(|t| context.now < t) && self.scope.applies(context)
    }

    fn applies(&self, unit: &Unit<'_>) -> bool {
        let strict = self.action == Action::Allow;
        if strict && unit.unreadable {
            return false;
        }
        let target = match &self.target {
            ToolTarget::Tool(name) => unit.tool.as_deref() == Some(name.as_str()),
            ToolTarget::Mcp { server, tool } => unit
                .mcp
                .as_ref()
                .is_some_and(|(s, t)| glob(server, s) && glob(tool, t)),
            ToolTarget::Class(name) => unit.class.is_some_and(|c| {
                if name == "outward" {
                    c.is_outward()
                } else {
                    c.name() == name
                }
            }),
        };
        if !target {
            return false;
        }
        match &self.pattern {
            None => true,
            Some(ArgPattern::Command(p)) => unit.command.is_some_and(|c| p.matches(c, strict)),
            Some(ArgPattern::Path(p)) => unit.path.as_ref().is_some_and(|n| n.matches(p, strict)),
            Some(ArgPattern::Fields(f)) => fields_match(f, unit.arguments, strict),
        }
    }

    fn reference(&self) -> RuleRef {
        RuleRef {
            id: self.id.clone(),
            action: self.action,
            scope: self.scope.clone(),
            source: self.source,
            note: self.note.clone(),
        }
    }
}

/// A set of tool rules: the built-in ones and the owner's.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PolicySet {
    pub(crate) rules: Vec<PolicyRule>,
}

impl PolicySet {
    /// A set with no rules: everything is asked about.
    pub fn empty() -> Self {
        Self::default()
    }

    /// The rules, in the order they were loaded.
    pub fn rules(&self) -> &[PolicyRule] {
        &self.rules
    }

    /// Decides one request; see [`decide`].
    pub fn decide(&self, request: &Request<'_>) -> Decision {
        decide(request, self)
    }
}

/// Whether a rule applies to some part of a request, scope and expiry aside.
pub(crate) fn rule_fires(rule: &PolicyRule, request: &Request<'_>) -> bool {
    units(request).iter().any(|u| rule.applies(u))
}

fn units<'a>(request: &Request<'a>) -> Vec<Unit<'a>> {
    let project = request.context.project;
    match request.subject {
        Subject::Command { tool, verdict } => {
            let tool = canonical_tool(tool);
            let mut out: Vec<Unit<'a>> = verdict
                .parts
                .iter()
                .map(|part| Unit {
                    tool: Some(tool.clone()),
                    mcp: None,
                    class: Some(&part.class),
                    command: part.command.as_ref(),
                    path: None,
                    arguments: None,
                    unreadable: part.command.is_none(),
                })
                .collect();
            if out.is_empty() {
                out.push(Unit {
                    tool: Some(tool),
                    mcp: None,
                    class: Some(&verdict.class),
                    command: None,
                    path: None,
                    arguments: None,
                    unreadable: true,
                });
            }
            out
        }
        Subject::Path { tool, path } => {
            let path = normalize_path(path, project);
            vec![Unit {
                tool: Some(canonical_tool(tool)),
                mcp: None,
                class: None,
                command: None,
                unreadable: path == NormPath::Unreadable,
                path: Some(path),
                arguments: None,
            }]
        }
        Subject::Tool {
            tool,
            arguments,
            class,
        } => vec![Unit {
            tool: Some(canonical_tool(tool)),
            mcp: None,
            class,
            command: None,
            path: None,
            arguments,
            unreadable: false,
        }],
        Subject::Mcp { call, class } => vec![Unit {
            tool: None,
            mcp: Some(mcp_names(call.server, call.tool)),
            class: Some(class),
            command: None,
            path: None,
            arguments: call.arguments,
            unreadable: false,
        }],
    }
}

/// Server and tool names in the form rules compare.
pub(crate) fn mcp_names(server: &str, tool: &str) -> (String, String) {
    (
        normalize_name(server),
        normalize_name(strip_client_prefix(tool)),
    )
}

/// An MCP name pattern in the form rules compare.
pub(crate) fn mcp_pattern(pattern: &str) -> String {
    if pattern == "*" {
        "*".to_owned()
    } else {
        normalize_pattern(pattern)
    }
}

/// Decides one request against a set of rules.
///
/// - Every rule that is in scope, not expired and applies counts; the strictest action wins:
///   `deny > ask > allow`. Order and scope do not matter, so a narrower rule cannot lift a
///   wider denial. Among rules with the deciding action, the narrowest scope is named.
/// - A rule that allows applies only to what is certain; one that asks or denies also to
///   what might match.
/// - An allowed outward action becomes ask ([`Reason::Outward`]).
/// - No rule: ask ([`Reason::NoRule`], or [`Reason::Unknown`] for an unreadable action).
/// - A compound command: each part is decided, the strictest part decides the whole.
pub fn decide(request: &Request<'_>, rules: &PolicySet) -> Decision {
    let mut best: Option<Decision> = None;
    for (index, unit) in units(request).iter().enumerate() {
        let mut decision = decide_unit(unit, &request.context, rules);
        if matches!(request.subject, Subject::Command { .. }) {
            decision.part = Some(index);
        }
        if best.as_ref().is_none_or(|b| decision.action > b.action) {
            best = Some(decision);
        }
    }
    best.unwrap_or(Decision {
        action: Action::Ask,
        rule: None,
        reason: Reason::Unknown,
        part: None,
    })
}

fn decide_unit(unit: &Unit<'_>, context: &Context<'_>, rules: &PolicySet) -> Decision {
    let chosen = rules
        .rules
        .iter()
        .filter(|r| r.active(context) && r.applies(unit))
        .fold(None::<&PolicyRule>, |best, rule| match best {
            Some(b)
                if (b.action, std::cmp::Reverse(b.scope.rank()))
                    >= (rule.action, std::cmp::Reverse(rule.scope.rank())) =>
            {
                Some(b)
            }
            _ => Some(rule),
        });
    let unknown = unit.unreadable || unit.class.is_some_and(|c| *c == Class::Unknown);
    match chosen {
        None => Decision {
            action: Action::Ask,
            rule: None,
            reason: if unknown {
                Reason::Unknown
            } else {
                Reason::NoRule
            },
            part: None,
        },
        Some(rule) => match unit.class {
            Some(class) if rule.action == Action::Allow && class.is_outward() => Decision {
                action: Action::Ask,
                rule: Some(rule.reference()),
                reason: Reason::Outward(class.clone()),
                part: None,
            },
            _ => Decision {
                action: rule.action,
                rule: Some(rule.reference()),
                reason: Reason::Rule,
                part: None,
            },
        },
    }
}

/// Why "remember" did not make a rule.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RememberError {
    /// An outward action is never allowed by a rule; it goes to the Outbox.
    #[error("an outward action ({0}) cannot be allowed by a rule")]
    Outward(String),
    /// What could not be read with certainty is not allowed by a rule.
    #[error("an action that could not be read with certainty cannot be allowed by a rule")]
    Unknown,
    /// The request has nothing a narrow rule could name.
    #[error("the request has nothing a narrow rule could name")]
    Unreadable,
}

/// The narrowest rules that cover one request, for "remember" on a confirmation card.
///
/// - A command: the exact program and up to two subcommand words (`cargo build`,
///   `gh pr view`), never a bare program with a wildcard; a program alone matches only
///   with no positional words at all. For `allow`, one rule per part, and every part must
///   be readable and neither outward nor unknown. For `ask` and `deny`, the deciding part.
/// - A path: that one file, relative inside the project, absolute outside it.
/// - An MCP call: that server and that tool.
/// - Another tool: the tool, and its `url` when it has one.
///
/// The rules come with [`Source::Remembered`], the scope given, no expiry and ids derived
/// from their content, so remembering the same thing twice gives the same id.
pub fn remember(
    request: &Request<'_>,
    action: Action,
    scope: Scope,
) -> Result<Vec<PolicyRule>, RememberError> {
    let make = |target: ToolTarget, pattern: Option<ArgPattern>| {
        let mut rule = PolicyRule {
            id: String::new(),
            action,
            target,
            pattern,
            scope: scope.clone(),
            source: Source::Remembered,
            expires_at: None,
            note: None,
            matches: Vec::new(),
            not_match: Vec::new(),
        };
        rule.id = remembered_id(&rule);
        rule
    };
    let refuse_allow = |class: Option<&Class>| -> Result<(), RememberError> {
        match class {
            Some(c) if action == Action::Allow && c.is_outward() => {
                Err(RememberError::Outward(c.name().to_owned()))
            }
            Some(Class::Unknown) if action == Action::Allow => Err(RememberError::Unknown),
            _ => Ok(()),
        }
    };
    match request.subject {
        Subject::Command { tool, verdict } => {
            let tool = canonical_tool(tool);
            let parts: Vec<_> = if action == Action::Allow {
                verdict.parts.iter().collect()
            } else {
                verdict.deciding_part().into_iter().collect()
            };
            if parts.is_empty() {
                return Err(RememberError::Unreadable);
            }
            let mut out: Vec<PolicyRule> = Vec::new();
            for part in parts {
                refuse_allow(Some(&part.class))?;
                let Some(command) = &part.command else {
                    return Err(if action == Action::Allow {
                        RememberError::Unknown
                    } else {
                        RememberError::Unreadable
                    });
                };
                let rule = make(
                    ToolTarget::Tool(tool.clone()),
                    Some(ArgPattern::Command(narrow_command(command))),
                );
                if !out.iter().any(|r| r.id == rule.id) {
                    out.push(rule);
                }
            }
            Ok(out)
        }
        Subject::Path { tool, path } => {
            let normalized = normalize_path(path, request.context.project);
            let exact = normalized
                .exact_form()
                .filter(|p| !p.contains(['*', '?']))
                .ok_or(if action == Action::Allow {
                    RememberError::Unknown
                } else {
                    RememberError::Unreadable
                })?;
            Ok(vec![make(
                ToolTarget::Tool(canonical_tool(tool)),
                Some(ArgPattern::Path(exact)),
            )])
        }
        Subject::Tool {
            tool,
            arguments,
            class,
        } => {
            refuse_allow(class)?;
            let url = arguments
                .and_then(|a| a.get("url"))
                .and_then(Value::as_str)
                .filter(|u| !u.contains('*'));
            let pattern = url.map(|u| ArgPattern::Fields(vec![("url".to_owned(), u.to_owned())]));
            Ok(vec![make(ToolTarget::Tool(canonical_tool(tool)), pattern)])
        }
        Subject::Mcp { call, class } => {
            refuse_allow(Some(class))?;
            let (server, tool) = mcp_names(call.server, call.tool);
            if server.is_empty() || tool.is_empty() {
                return Err(RememberError::Unreadable);
            }
            Ok(vec![make(ToolTarget::Mcp { server, tool }, None)])
        }
    }
}

/// Program and up to two subcommand-like words that are certain.
fn narrow_command(command: &CommandWords) -> CommandPattern {
    let mut words = Vec::new();
    for (i, &at) in command.positionals.iter().enumerate().take(2) {
        let Some(arg) = command.args.get(at) else {
            break;
        };
        let subcommand_like = arg
            .text
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
            && arg
                .text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if i >= command.certain || arg.dynamic || !subcommand_like {
            break;
        }
        words.push(arg.text.clone());
    }
    let exact = words.is_empty();
    CommandPattern {
        program: command.program.clone(),
        words,
        options: Vec::new(),
        exact,
    }
}

/// `remember-` and a hash of what the rule says.
fn remembered_id(rule: &PolicyRule) -> String {
    // FNV-1a: stable across runs and builds, unlike the standard hasher.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let text = format!(
        "{}|{:?}|{:?}|{:?}",
        rule.action.name(),
        rule.target,
        rule.pattern,
        rule.scope
    );
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("remember-{hash:016x}")
}

/// The language of an explanation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    /// Russian.
    Ru,
    /// English.
    En,
}

impl Decision {
    /// A short text for the owner: what happens and why, which rule and where it came from.
    pub fn explain(&self, lang: Lang) -> String {
        let verb = match (lang, self.action) {
            (Lang::Ru, Action::Allow) => "Разрешено",
            (Lang::Ru, Action::Ask) => "Спросить",
            (Lang::Ru, Action::Deny) => "Запрещено",
            (Lang::En, Action::Allow) => "Allowed",
            (Lang::En, Action::Ask) => "Ask",
            (Lang::En, Action::Deny) => "Denied",
        };
        let rule = self.rule.as_ref().map(|r| describe_rule(r, lang));
        let mut text = match (&self.reason, lang, rule) {
            (Reason::NoRule, Lang::Ru, _) => format!("{verb}: нет подходящего правила."),
            (Reason::NoRule, Lang::En, _) => format!("{verb}: no rule applies."),
            (Reason::Unknown, Lang::Ru, _) => format!(
                "{verb}: действие не удалось разобрать с уверенностью, и правила для него нет."
            ),
            (Reason::Unknown, Lang::En, _) => {
                format!("{verb}: the action could not be read with certainty and no rule applies.")
            }
            (Reason::Outward(class), Lang::Ru, Some(rule)) => format!(
                "{verb}: правило {rule} разрешает, но это действие наружу ({}), оно ждёт подтверждения в «Исходящих».",
                class.name()
            ),
            (Reason::Outward(class), Lang::En, Some(rule)) => format!(
                "{verb}: rule {rule} allows it, but it is an outward action ({}) and waits for confirmation in the Outbox.",
                class.name()
            ),
            (_, Lang::Ru, Some(rule)) => format!("{verb} по правилу {rule}."),
            (_, Lang::En, Some(rule)) => format!("{verb} by rule {rule}."),
            (_, _, None) => format!("{verb}."),
        };
        if let Some(note) = self.rule.as_ref().and_then(|r| r.note.as_deref())
            && !note.trim().is_empty()
        {
            text.push(' ');
            text.push_str(note.trim());
        }
        text
    }
}

fn describe_rule(rule: &RuleRef, lang: Lang) -> String {
    let (source, scope) = match lang {
        Lang::Ru => (
            match rule.source {
                Source::Builtin => "встроенное",
                Source::Owner => "владельца",
                Source::Remembered => "из «запомнить»",
            },
            match &rule.scope {
                Scope::All => "везде".to_owned(),
                Scope::Agent(a) => format!("для агента {a}"),
                Scope::Project(p) => format!("в проекте {p}"),
                Scope::Session(s) => format!("в сессии {s}"),
            },
        ),
        Lang::En => (
            match rule.source {
                Source::Builtin => "built-in",
                Source::Owner => "owner's",
                Source::Remembered => "remembered",
            },
            match &rule.scope {
                Scope::All => "everywhere".to_owned(),
                Scope::Agent(a) => format!("for agent {a}"),
                Scope::Project(p) => format!("in project {p}"),
                Scope::Session(s) => format!("in session {s}"),
            },
        ),
    };
    match lang {
        Lang::Ru => format!("«{}» ({source}, {scope})", rule.id),
        Lang::En => format!("“{}” ({source}, {scope})", rule.id),
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

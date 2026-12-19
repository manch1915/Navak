//! Tool rules as data: the TOML format, its checks, reading and writing.
//!
//! ```toml
//! version = 1
//!
//! [[rule]]
//! id = "no-force-push"
//! action = "deny"                   # allow | ask | deny
//! tool = "Bash"                     # or mcp = "telegram/send_*", or class = "git_push"
//! command = "git push --force"      # or path = "src/**", or args = { url = "https://docs.rs/*" }
//! scope = "all"                     # or { agent = "claude" }, { project = "C:/x" }, { session = "id" }
//! expires = 2026-12-31T00:00:00+04:00
//! note = "force push only by hand"
//! match = ["git -C . push -f origin main"]
//! not_match = ["git push origin main"]
//! ```
//!
//! A file is applied whole or not at all: any error rejects it, and the examples of every
//! rule are run before it is accepted. Errors never carry the text of a command, a path or
//! an argument.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use toml::value::{Date, Datetime, Offset, Time};

use crate::policy::{
    Action, Context, PolicyRule, PolicySet, Request, Scope, Source, Subject, ToolTarget,
    canonical_tool, is_path_tool, mcp_pattern, rule_fires,
};
use crate::policy_match::{ArgPattern, CommandPattern, normalize_path_pattern};
use crate::rules::{MAX_ENTRIES, MAX_ID_LEN, MAX_RULES_BYTES};
use crate::{Class, McpCall, McpRuleSet, RuleSet, RulesError, Shell, ToolHints};

const BUILTIN_POLICY: &str = include_str!("../rules/policy.toml");

/// Longest note, in characters.
const MAX_NOTE_CHARS: usize = 500;
/// Project folder that relative example paths are read against.
const EXAMPLE_PROJECT: &str = "C:/project";

/// A tool rule file could not be used. Nothing of it was applied.
#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    /// The file is larger than the limit.
    #[error("the tool rule file is {size} bytes, the limit is {limit}")]
    TooLarge {
        /// Size of the file.
        size: usize,
        /// The limit.
        limit: usize,
    },
    /// The file is not valid TOML or does not follow the format.
    #[error("the tool rule file does not follow the format: {message}")]
    Syntax {
        /// What the TOML reader reported.
        message: String,
    },
    /// The `version` field is not one this crate reads.
    #[error("tool rule file version {found} is not supported, expected 1")]
    Version {
        /// The version in the file.
        found: u32,
    },
    /// The file has more rules than the limit.
    #[error("the tool rule file has {count} rules, the limit is {limit}")]
    TooMany {
        /// Rules in the file.
        count: usize,
        /// The limit.
        limit: usize,
    },
    /// A rule id is empty, too long or has characters other than `a-z`, `0-9`, `-`, `_`.
    #[error(
        "a rule id is empty, longer than {MAX_ID_LEN} characters or has other characters than a-z, 0-9, - and _"
    )]
    BadId,
    /// Two rules have the same id.
    #[error("rule id `{id}` is used twice")]
    DuplicateRule {
        /// The id.
        id: String,
    },
    /// A rule breaks one of the format's requirements.
    #[error("rule `{id}`: {problem}")]
    Invalid {
        /// The rule id.
        id: String,
        /// What is wrong.
        problem: &'static str,
    },
    /// An example of a rule does not give the result it promises.
    #[error("rule `{id}`: example {index} in `{list}` gives the wrong result")]
    Example {
        /// The rule id.
        id: String,
        /// `match` or `not_match`.
        list: &'static str,
        /// Position of the example in the list, from 0.
        index: usize,
    },
    /// The classifier rules the examples are run with could not be loaded.
    #[error("the classifier rules could not be loaded: {0}")]
    Classifier(#[from] RulesError),
    /// The rules could not be written as TOML.
    #[error("the tool rules could not be written: {message}")]
    Write {
        /// What the TOML writer reported.
        message: String,
    },
}

/// An example request for a rule: it must (`match`) or must not (`not_match`) apply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PolicyExample {
    /// A `bash` command for command and class rules, a path for path rules.
    Text(String),
    /// An MCP call.
    Mcp {
        /// The server.
        server: String,
        /// The tool.
        tool: String,
        /// The arguments.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Map<String, Value>>,
    },
    /// A command for another shell.
    Command {
        /// The command line.
        command: String,
        /// The shell.
        shell: Shell,
    },
    /// A path with the project folder it is read against.
    Path {
        /// The path.
        path: String,
        /// The project folder; `C:/project` when not given.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// Arguments of the rule's own tool.
    Args {
        /// The arguments.
        args: Map<String, Value>,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    version: u32,
    #[serde(default, rename = "rule")]
    rules: Vec<RuleDef>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleDef {
    id: String,
    action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mcp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    exact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    args: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<ScopeDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires: Option<Datetime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(default, rename = "match", skip_serializing_if = "Vec::is_empty")]
    matches: Vec<PolicyExample>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    not_match: Vec<PolicyExample>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
enum ScopeDef {
    Word(String),
    Agent { agent: String },
    Project { project: String },
    Session { session: String },
}

impl PolicySet {
    /// The built-in rules from `rules/policy.toml`.
    pub fn builtin() -> Result<Self, PolicyError> {
        let commands = RuleSet::builtin()?;
        let mcp = McpRuleSet::builtin()?;
        load(
            &Self::empty(),
            BUILTIN_POLICY,
            Source::Builtin,
            &commands,
            &mcp,
        )
    }

    /// This set plus the rules of an owner's file. The file is checked whole, examples
    /// included (commands and MCP calls in examples are classified with `commands` and
    /// `mcp`); on any error nothing is added and `self` is unchanged.
    pub fn with_toml(
        &self,
        text: &str,
        commands: &RuleSet,
        mcp: &McpRuleSet,
    ) -> Result<Self, PolicyError> {
        load(self, text, Source::Owner, commands, mcp)
    }

    /// This set plus one rule, checked the same way as a rule from a file. A rule whose id
    /// is already present is not added twice when it says the same thing.
    pub fn with_rule(
        &self,
        rule: PolicyRule,
        commands: &RuleSet,
        mcp: &McpRuleSet,
    ) -> Result<Self, PolicyError> {
        if self.rules.contains(&rule) {
            return Ok(self.clone());
        }
        let text = to_toml(std::slice::from_ref(&rule))?;
        load(self, &text, rule.source, commands, mcp)
    }

    /// The rules that are not built in, as a file [`PolicySet::with_toml`] reads back.
    pub fn to_toml(&self) -> Result<String, PolicyError> {
        let own: Vec<PolicyRule> = self
            .rules
            .iter()
            .filter(|r| r.source != Source::Builtin)
            .cloned()
            .collect();
        to_toml(&own)
    }
}

fn to_toml(rules: &[PolicyRule]) -> Result<String, PolicyError> {
    let file = PolicyFile {
        version: 1,
        rules: rules.iter().map(to_def).collect(),
    };
    toml::to_string(&file).map_err(|e| PolicyError::Write {
        message: e.to_string(),
    })
}

pub(crate) fn to_def(rule: &PolicyRule) -> RuleDef {
    let (tool, mcp, class) = match &rule.target {
        ToolTarget::Tool(t) => (Some(t.clone()), None, None),
        ToolTarget::Mcp { server, tool } => (None, Some(format!("{server}/{tool}")), None),
        ToolTarget::Class(c) => (None, None, Some(c.clone())),
    };
    let (command, exact, path, args) = match &rule.pattern {
        None => (None, false, None, None),
        Some(ArgPattern::Command(p)) => (Some(p.to_text()), p.exact, None, None),
        Some(ArgPattern::Path(p)) => (None, false, Some(p.clone()), None),
        Some(ArgPattern::Fields(f)) => (
            None,
            false,
            None,
            Some(
                f.iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect(),
            ),
        ),
    };
    RuleDef {
        id: rule.id.clone(),
        action: rule.action.name().to_owned(),
        tool,
        mcp,
        class,
        command,
        exact,
        path,
        args,
        scope: match &rule.scope {
            Scope::All => None,
            Scope::Agent(agent) => Some(ScopeDef::Agent {
                agent: agent.clone(),
            }),
            Scope::Project(project) => Some(ScopeDef::Project {
                project: project.clone(),
            }),
            Scope::Session(session) => Some(ScopeDef::Session {
                session: session.clone(),
            }),
        },
        source: Some(rule.source.name().to_owned()),
        expires: rule.expires_at.and_then(datetime_from_unix),
        note: rule.note.clone(),
        matches: rule.matches.clone(),
        not_match: rule.not_match.clone(),
    }
}

fn load(
    base: &PolicySet,
    text: &str,
    default_source: Source,
    commands: &RuleSet,
    mcp: &McpRuleSet,
) -> Result<PolicySet, PolicyError> {
    if text.len() > MAX_RULES_BYTES {
        return Err(PolicyError::TooLarge {
            size: text.len(),
            limit: MAX_RULES_BYTES,
        });
    }
    let file: PolicyFile = toml::from_str(text).map_err(|e| PolicyError::Syntax {
        message: e.message().to_owned(),
    })?;
    if file.version != 1 {
        return Err(PolicyError::Version {
            found: file.version,
        });
    }
    if file.rules.len() > MAX_ENTRIES || base.rules.len() + file.rules.len() > MAX_ENTRIES * 2 {
        return Err(PolicyError::TooMany {
            count: file.rules.len(),
            limit: MAX_ENTRIES,
        });
    }
    let mut out = base.clone();
    for def in file.rules {
        let rule = compile(def, default_source)?;
        if out.rules.iter().any(|r| r.id == rule.id) {
            return Err(PolicyError::DuplicateRule { id: rule.id });
        }
        check_examples(&rule, commands, mcp)?;
        out.rules.push(rule);
    }
    Ok(out)
}

pub(crate) fn compile(def: RuleDef, default_source: Source) -> Result<PolicyRule, PolicyError> {
    let id = def.id;
    if id.is_empty()
        || id.len() > MAX_ID_LEN
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(PolicyError::BadId);
    }
    let invalid = |problem: &'static str| PolicyError::Invalid {
        id: id.clone(),
        problem,
    };
    let action = match def.action.as_str() {
        "allow" => Action::Allow,
        "ask" => Action::Ask,
        "deny" => Action::Deny,
        _ => return Err(invalid("`action` is allow, ask or deny")),
    };
    let target = match (def.tool, def.mcp, def.class) {
        (Some(tool), None, None) => {
            let tool = canonical_tool(&tool);
            if tool.is_empty() || tool.len() > MAX_ID_LEN || tool.contains(['*', '/', ' ']) {
                return Err(invalid("`tool` names one tool"));
            }
            ToolTarget::Tool(tool)
        }
        (None, Some(mcp), None) => {
            let Some((server, tool)) = mcp.split_once('/') else {
                return Err(invalid("`mcp` is written `server/tool`"));
            };
            let (server, tool) = (mcp_pattern(server.trim()), mcp_pattern(tool.trim()));
            if server.is_empty() || tool.is_empty() || mcp.len() > MAX_ID_LEN * 4 {
                return Err(invalid("`mcp` is written `server/tool`"));
            }
            ToolTarget::Mcp { server, tool }
        }
        (None, None, Some(class)) => {
            if class.is_empty()
                || class.len() > MAX_ID_LEN
                || !class
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(invalid("a class name has only a-z, 0-9 and _"));
            }
            ToolTarget::Class(class)
        }
        _ => {
            return Err(invalid(
                "a rule names exactly one of `tool`, `mcp` and `class`",
            ));
        }
    };
    if action == Action::Allow
        && let ToolTarget::Class(class) = &target
        && class != "safe"
    {
        return Err(invalid(
            "only `safe` can be allowed by class; outward actions go to the Outbox and unknown ones are asked about",
        ));
    }
    if def.exact && def.command.is_none() {
        return Err(invalid("`exact` goes with `command`"));
    }
    let pattern = match (def.command, def.path, def.args) {
        (None, None, None) => None,
        (Some(command), None, None) => {
            if !matches!(&target, ToolTarget::Tool(t) if t == "bash") {
                return Err(invalid("`command` goes with `tool = \"Bash\"`"));
            }
            Some(ArgPattern::Command(
                CommandPattern::parse(&command, def.exact).map_err(invalid)?,
            ))
        }
        (None, Some(path), None) => {
            if !matches!(&target, ToolTarget::Tool(t) if is_path_tool(t)) {
                return Err(invalid("`path` goes with a tool that works on paths"));
            }
            Some(ArgPattern::Path(
                normalize_path_pattern(&path).map_err(invalid)?,
            ))
        }
        (None, None, Some(args)) => {
            let fits = match &target {
                ToolTarget::Mcp { .. } => true,
                ToolTarget::Tool(t) => t != "bash" && !is_path_tool(t),
                ToolTarget::Class(_) => false,
            };
            if !fits {
                return Err(invalid(
                    "`args` goes with an MCP tool or a tool without a path",
                ));
            }
            if args.is_empty() || args.len() > 32 {
                return Err(invalid("`args` names 1 to 32 fields"));
            }
            let mut fields = Vec::new();
            for (name, value) in args {
                let Value::String(pattern) = value else {
                    return Err(invalid("a value in `args` is a text pattern"));
                };
                if pattern.is_empty() || pattern.len() > 1024 || name.is_empty() {
                    return Err(invalid("a field in `args` is empty or too long"));
                }
                fields.push((name, pattern));
            }
            Some(ArgPattern::Fields(fields))
        }
        _ => {
            return Err(invalid(
                "a rule has at most one of `command`, `path` and `args`",
            ));
        }
    };
    let scope = match def.scope {
        None => Scope::All,
        Some(ScopeDef::Word(word)) if word == "all" => Scope::All,
        Some(ScopeDef::Word(_)) => {
            return Err(invalid(
                "`scope` is \"all\" or a table with agent, project or session",
            ));
        }
        Some(ScopeDef::Agent { agent }) if !agent.trim().is_empty() => {
            Scope::Agent(agent.trim().to_lowercase())
        }
        Some(ScopeDef::Project { project }) if !project.trim().is_empty() => {
            Scope::Project(project)
        }
        Some(ScopeDef::Session { session }) if !session.trim().is_empty() => {
            Scope::Session(session)
        }
        Some(_) => return Err(invalid("the `scope` value is empty")),
    };
    let source = match def.source.as_deref() {
        None => default_source,
        Some("owner") if default_source != Source::Builtin => Source::Owner,
        Some("remembered") if default_source != Source::Builtin => Source::Remembered,
        Some("builtin") if default_source == Source::Builtin => Source::Builtin,
        Some(_) => {
            return Err(invalid(
                "`source` is owner or remembered; built-in rules come only with Navak",
            ));
        }
    };
    let bare_program = matches!(
        &pattern,
        Some(ArgPattern::Command(CommandPattern { words, exact: false, .. })) if words.is_empty()
    );
    let whole_shell = pattern.is_none() && matches!(&target, ToolTarget::Tool(t) if t == "bash");
    if source == Source::Remembered && action == Action::Allow && (bare_program || whole_shell) {
        return Err(invalid(
            "a remembered rule that allows names the tool and its arguments narrowly",
        ));
    }
    let expires_at = match def.expires {
        None => None,
        Some(dt) => Some(unix_from_datetime(&dt).ok_or_else(|| {
            invalid("`expires` is a date and time with an offset, like 2026-12-31T00:00:00+04:00")
        })?),
    };
    if def
        .note
        .as_ref()
        .is_some_and(|n| n.chars().count() > MAX_NOTE_CHARS)
    {
        return Err(invalid("the note is longer than 500 characters"));
    }
    Ok(PolicyRule {
        id,
        action,
        target,
        pattern,
        scope,
        source,
        expires_at,
        note: def.note,
        matches: def.matches,
        not_match: def.not_match,
    })
}

pub(crate) fn check_examples(
    rule: &PolicyRule,
    commands: &RuleSet,
    mcp: &McpRuleSet,
) -> Result<(), PolicyError> {
    let lists = [
        ("match", &rule.matches, true),
        ("not_match", &rule.not_match, false),
    ];
    for (list, examples, wanted) in lists {
        for (index, example) in examples.iter().enumerate() {
            let fires = example_fires(rule, example, commands, mcp).ok_or_else(|| {
                PolicyError::Invalid {
                    id: rule.id.clone(),
                    problem: "an example does not fit the rule's target",
                }
            })?;
            if fires != wanted {
                return Err(PolicyError::Example {
                    id: rule.id.clone(),
                    list,
                    index,
                });
            }
        }
    }
    Ok(())
}

/// Whether the rule applies to the example, scope and expiry aside; none when the example
/// is of a kind the rule's target cannot see.
fn example_fires(
    rule: &PolicyRule,
    example: &PolicyExample,
    commands: &RuleSet,
    mcp: &McpRuleSet,
) -> Option<bool> {
    let tool = match &rule.target {
        ToolTarget::Tool(t) => t.as_str(),
        _ => "bash",
    };
    let path_rule = matches!(&rule.target, ToolTarget::Tool(t) if is_path_tool(t));
    let fire = |subject: Subject<'_>, project: Option<&str>| {
        let context = Context {
            agent: "example",
            project,
            session: None,
            now: i64::MIN,
        };
        rule_fires(rule, &Request { context, subject })
    };
    let command = |text: &str, shell: Shell| {
        let verdict = commands.classify(text, shell);
        fire(
            Subject::Command {
                tool,
                verdict: &verdict,
            },
            None,
        )
    };
    match example {
        PolicyExample::Text(text) if path_rule => Some(fire(
            Subject::Path { tool, path: text },
            Some(EXAMPLE_PROJECT),
        )),
        PolicyExample::Path { path, project } if path_rule => Some(fire(
            Subject::Path { tool, path },
            Some(project.as_deref().unwrap_or(EXAMPLE_PROJECT)),
        )),
        PolicyExample::Text(text) if tool == "bash" => Some(command(text, Shell::Posix)),
        PolicyExample::Command { command: c, shell } if tool == "bash" => Some(command(c, *shell)),
        PolicyExample::Mcp { server, tool, args } => {
            let call = McpCall {
                server,
                tool,
                arguments: args.as_ref(),
                hints: ToolHints::default(),
            };
            let verdict = mcp.classify(&call);
            let class: &Class = verdict.class();
            Some(fire(Subject::Mcp { call, class }, None))
        }
        PolicyExample::Args { args } if !path_rule && tool != "bash" => Some(fire(
            Subject::Tool {
                tool,
                arguments: Some(args),
                class: None,
            },
            None,
        )),
        _ => None,
    }
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Unix seconds of a TOML date-time that has a date, a time and an offset.
pub(crate) fn unix_from_datetime(dt: &Datetime) -> Option<i64> {
    let date = dt.date?;
    let time = dt.time?;
    let offset_minutes = match dt.offset? {
        Offset::Z => 0,
        Offset::Custom { minutes } => i64::from(minutes),
    };
    let days = days_from_civil(
        i64::from(date.year),
        i64::from(date.month),
        i64::from(date.day),
    );
    let seconds = i64::from(time.hour) * 3600
        + i64::from(time.minute) * 60
        + i64::from(time.second.unwrap_or(0));
    Some(days * 86_400 + seconds - offset_minutes * 60)
}

fn datetime_from_unix(unix: i64) -> Option<Datetime> {
    let days = unix.div_euclid(86_400);
    let rest = unix.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Some(Datetime {
        date: Some(Date {
            year: u16::try_from(year).ok()?,
            month: u8::try_from(month).ok()?,
            day: u8::try_from(day).ok()?,
        }),
        time: Some(Time {
            hour: u8::try_from(rest / 3600).ok()?,
            minute: u8::try_from(rest % 3600 / 60).ok()?,
            second: Some(u8::try_from(rest % 60).ok()?),
            nanosecond: None,
        }),
        offset: Some(Offset::Z),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip() {
        let dt: Datetime = "2026-12-31T00:00:00+04:00".parse().unwrap_or_else(|_| {
            panic!("parses");
        });
        let unix = unix_from_datetime(&dt);
        assert_eq!(unix, Some(1_798_660_800));
        let back = unix.and_then(datetime_from_unix);
        assert_eq!(
            back.map(|d| d.to_string()),
            Some("2026-12-30T20:00:00Z".to_owned())
        );
        let local: Datetime = "2026-12-31T00:00:00".parse().unwrap_or_else(|_| {
            panic!("parses");
        });
        assert_eq!(unix_from_datetime(&local), None);
    }
}

//! Rules for MCP tool calls as data: the TOML format, its checks and the compiled set.
//!
//! A rule names server kinds (mail, messenger, tracker, ...), shapes of tool names and,
//! when the name alone says too little, argument values. Names are compared after
//! [`normalize`]: `sendMessage`, `send-message` and `Send_Message` are all `send_message`.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::mcp::{McpCall, ToolHints};
use crate::rules::{MAX_ENTRIES, MAX_ID_LEN, MAX_RULES_BYTES, parse_class};
use crate::{Class, RulesError};

const DEFAULT_MCP_RULES: &str = include_str!("../rules/mcp.toml");

/// Longest server or tool name, in bytes, that is read; a longer one is
/// [`Class::Unknown`](crate::Class::Unknown).
pub(crate) const MAX_NAME_LEN: usize = 512;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpRulesFile {
    version: u32,
    #[serde(default)]
    write_words: Vec<String>,
    #[serde(default, rename = "server")]
    servers: Vec<ServerDef>,
    #[serde(default, rename = "rule")]
    rules: Vec<RuleDef>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerDef {
    kind: String,
    names: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleDef {
    id: String,
    class: String,
    #[serde(default)]
    servers: Vec<String>,
    tools: Vec<String>,
    #[serde(default)]
    unless_tokens: Vec<String>,
    #[serde(default)]
    allow_tokens: Vec<String>,
    #[serde(default)]
    args: Option<ArgsDef>,
    reason: String,
    #[serde(rename = "match")]
    matches: Vec<ExampleDef>,
    not_match: Vec<ExampleDef>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArgsDef {
    names: Vec<String>,
    values: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExampleDef {
    #[serde(default = "any_server")]
    server: String,
    tool: String,
    #[serde(default)]
    args: Option<Map<String, Value>>,
    #[serde(default)]
    hints: ToolHints,
}

fn any_server() -> String {
    "any".to_owned()
}

/// One compiled rule.
#[derive(Debug, Clone)]
pub(crate) struct Rule {
    pub(crate) id: String,
    pub(crate) class: Class,
    /// Server kinds; empty means any server.
    kinds: Vec<String>,
    /// Glob patterns on the normalized tool name.
    tools: Vec<String>,
    /// Tool name tokens that stop the rule.
    unless_tokens: Vec<String>,
    /// Write words a `safe` rule tolerates (`create` for `create_draft`).
    allow_tokens: Vec<String>,
    args: Option<(Vec<String>, Vec<String>)>,
}

/// Rules for MCP tool calls: the built-in file, optionally extended by the owner's.
///
/// As with [`RuleSet`](crate::RuleSet), rules only add: the strictest class of all rules that
/// fire wins, so an added `safe` rule cannot make a tool another rule calls outward safe.
#[derive(Debug, Clone)]
pub struct McpRuleSet {
    /// Server kind → names (each a token sequence) that mark it.
    pub(crate) kinds: HashMap<String, Vec<Vec<String>>>,
    pub(crate) write_words: HashSet<String>,
    pub(crate) rules: Vec<Rule>,
}

impl McpRuleSet {
    /// The built-in rules from `rules/mcp.toml`, with their examples checked.
    pub fn builtin() -> Result<Self, RulesError> {
        Self::from_toml(DEFAULT_MCP_RULES)
    }

    /// Rules from one TOML file alone, with their examples checked.
    pub fn from_toml(text: &str) -> Result<Self, RulesError> {
        let empty = Self {
            kinds: HashMap::new(),
            write_words: HashSet::new(),
            rules: Vec::new(),
        };
        empty.with_rules(text)
    }

    /// This set plus the rules of another TOML file, with the new examples checked against
    /// the combined set.
    pub fn with_rules(mut self, text: &str) -> Result<Self, RulesError> {
        if text.len() > MAX_RULES_BYTES {
            return Err(RulesError::TooLarge {
                size: text.len(),
                limit: MAX_RULES_BYTES,
            });
        }
        let file: McpRulesFile = toml::from_str(text).map_err(|e| RulesError::Syntax {
            message: e.message().to_owned(),
        })?;
        if file.version != 1 {
            return Err(RulesError::Version {
                found: file.version,
            });
        }
        let count = file.servers.len() + file.rules.len() + file.write_words.len();
        if count > MAX_ENTRIES || self.rules.len() + count > MAX_ENTRIES * 2 {
            return Err(RulesError::TooMany {
                count,
                limit: MAX_ENTRIES,
            });
        }
        for word in &file.write_words {
            let word = normalize(word);
            if word.is_empty() || word.contains('_') {
                return Err(RulesError::Syntax {
                    message: "a write word is one word of a-z and 0-9".to_owned(),
                });
            }
            self.write_words.insert(word);
        }
        for def in file.servers {
            check_name(&def.kind, "server kind")?;
            let names = self.kinds.entry(def.kind).or_default();
            for name in def.names {
                let normalized = normalize(&name);
                let words: Vec<String> =
                    tokens(&normalized).into_iter().map(str::to_owned).collect();
                if words.is_empty() {
                    return Err(RulesError::Syntax {
                        message: "a server name is empty".to_owned(),
                    });
                }
                names.push(words);
            }
        }

        let mut ids: HashSet<String> = self.rules.iter().map(|r| r.id.clone()).collect();
        let mut examples = Vec::new();
        for def in file.rules {
            let rule = compile_rule(&def, &self.kinds)?;
            if !ids.insert(rule.id.clone()) {
                return Err(RulesError::DuplicateRule { id: rule.id });
            }
            examples.push((self.rules.len(), def.matches, def.not_match));
            self.rules.push(rule);
        }

        for (index, matches, not_match) in examples {
            let (id, class) = (&self.rules[index].id, &self.rules[index].class);
            for (n, example) in matches.iter().enumerate() {
                let verdict = self.classify(&example.call());
                let part = verdict.verdict.parts.first();
                let gives = part.is_some_and(|p| p.matched.iter().any(|m| m == id))
                    && verdict.verdict.class == *class;
                if !gives {
                    return Err(RulesError::Example {
                        id: id.clone(),
                        list: "match",
                        index: n,
                    });
                }
            }
            for (n, example) in not_match.iter().enumerate() {
                if self.fired(&example.call()).contains(&index) {
                    return Err(RulesError::Example {
                        id: id.clone(),
                        list: "not_match",
                        index: n,
                    });
                }
            }
        }
        Ok(self)
    }

    /// Ids of all rules, in the order they were loaded.
    pub fn rule_ids(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().map(|r| r.id.as_str())
    }

    /// Indexes of the rules that fire on a call, in file order.
    pub(crate) fn fired(&self, call: &McpCall<'_>) -> Vec<usize> {
        let server = normalize(call.server);
        let tool = normalize(strip_client_prefix(call.tool));
        let tool_tokens = tokens(&tool);
        let kinds = self.kinds_of(&tokens(&server), tool_tokens.first().copied());
        self.rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.fires(self, &kinds, &tool, &tool_tokens, call.arguments))
            .map(|(i, _)| i)
            .collect()
    }

    /// Whether a normalized tool name has a write word as one of its tokens.
    pub(crate) fn has_write_word(&self, tool: &str) -> bool {
        tokens(tool).iter().any(|t| self.write_words.contains(*t))
    }

    /// Kinds of a server, from its own name and from the first word of the tool name
    /// (`slack_send_message` on a server whose name is an id).
    fn kinds_of(&self, server: &[&str], tool_first: Option<&str>) -> HashSet<&str> {
        let mut kinds = HashSet::new();
        for (kind, names) in &self.kinds {
            let hit = names.iter().any(|name| {
                contains_run(server, name)
                    || (name.len() == 1 && tool_first == Some(name[0].as_str()))
            });
            if hit {
                kinds.insert(kind.as_str());
            }
        }
        kinds
    }
}

impl ExampleDef {
    fn call(&self) -> McpCall<'_> {
        McpCall {
            server: &self.server,
            tool: &self.tool,
            arguments: self.args.as_ref(),
            hints: self.hints,
        }
    }
}

impl Rule {
    fn fires(
        &self,
        set: &McpRuleSet,
        kinds: &HashSet<&str>,
        tool: &str,
        tool_tokens: &[&str],
        arguments: Option<&Map<String, Value>>,
    ) -> bool {
        if !self.kinds.is_empty() && !self.kinds.iter().any(|k| kinds.contains(k.as_str())) {
            return false;
        }
        if !self.tools.iter().any(|pattern| glob(pattern, tool)) {
            return false;
        }
        if tool_tokens
            .iter()
            .any(|t| self.unless_tokens.iter().any(|u| u == t))
        {
            return false;
        }
        // A `safe` rule gives way to any write word in the name, unless it names that word.
        if self.class == Class::Safe
            && tool_tokens
                .iter()
                .any(|t| set.write_words.contains(*t) && !self.allow_tokens.iter().any(|a| a == t))
        {
            return false;
        }
        match &self.args {
            None => true,
            Some((names, values)) => arguments.is_some_and(|args| {
                args.iter().any(|(name, value)| {
                    names.iter().any(|n| *n == normalize(name))
                        && value
                            .as_str()
                            .is_some_and(|v| values.iter().any(|w| *w == normalize(v)))
                })
            }),
        }
    }
}

fn check_name(name: &str, what: &str) -> Result<(), RulesError> {
    if name.is_empty()
        || name.len() > MAX_ID_LEN
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(RulesError::Syntax {
            message: format!("a {what} has only a-z, 0-9 and _"),
        });
    }
    Ok(())
}

fn compile_rule(
    def: &RuleDef,
    kinds: &HashMap<String, Vec<Vec<String>>>,
) -> Result<Rule, RulesError> {
    let id = &def.id;
    if id.is_empty()
        || id.len() > MAX_ID_LEN
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(RulesError::BadId);
    }
    let invalid = |problem: &'static str| RulesError::Invalid {
        id: id.clone(),
        problem,
    };
    let class = parse_class(id, &def.class)?;
    if def.matches.is_empty() || def.not_match.is_empty() {
        return Err(invalid(
            "a rule needs at least one `match` and one `not_match` example",
        ));
    }
    if def.reason.trim().is_empty() {
        return Err(invalid("`reason` is empty"));
    }
    if def.servers.iter().any(|k| !kinds.contains_key(k)) {
        return Err(invalid(
            "`servers` names a kind no `[[server]]` entry defines",
        ));
    }
    let tools: Vec<String> = def.tools.iter().map(|t| normalize_pattern(t)).collect();
    if tools.is_empty() || tools.iter().any(|t| t.is_empty()) {
        return Err(invalid("`tools` must have at least one non-empty pattern"));
    }
    if class == Class::Safe && tools.iter().any(|t| t == "*") {
        return Err(invalid("a `safe` rule cannot match every tool"));
    }
    if class == Class::Safe && def.args.is_some() {
        return Err(invalid("a `safe` rule cannot depend on arguments"));
    }
    if tools.iter().any(|t| t == "*") && def.args.is_none() && def.servers.is_empty() {
        return Err(invalid(
            "a rule for every tool of every server needs `args`",
        ));
    }
    let args = match &def.args {
        Some(a) if a.names.is_empty() || a.values.is_empty() => {
            return Err(invalid("`args` needs names and values"));
        }
        Some(a) => Some((
            a.names.iter().map(|n| normalize(n)).collect(),
            a.values.iter().map(|v| normalize(v)).collect(),
        )),
        None => None,
    };
    Ok(Rule {
        id: id.clone(),
        class,
        kinds: def.servers.clone(),
        tools,
        unless_tokens: def.unless_tokens.iter().map(|t| normalize(t)).collect(),
        allow_tokens: def.allow_tokens.iter().map(|t| normalize(t)).collect(),
        args,
    })
}

/// A client's own prefix on a tool name (`mcp__telegram__send_message`) is not part of it.
pub(crate) fn strip_client_prefix(tool: &str) -> &str {
    let Some(rest) = tool.strip_prefix("mcp__") else {
        return tool;
    };
    match rest.split_once("__") {
        Some((_, name)) if !name.is_empty() => name,
        _ => tool,
    }
}

/// Lower case words joined by `_`: camel case is split, every other character separates.
pub(crate) fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 8);
    let mut previous: Option<char> = None;
    for c in name.chars() {
        if c.is_alphanumeric() {
            let boundary = c.is_uppercase()
                && previous.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit());
            if boundary && !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        previous = Some(c);
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// [`normalize`] for a pattern: `*` is kept.
pub(crate) fn normalize_pattern(pattern: &str) -> String {
    pattern
        .split('*')
        .map(|piece| {
            let lead = piece.starts_with(|c: char| !c.is_alphanumeric()) && !piece.is_empty();
            let trail = piece.ends_with(|c: char| !c.is_alphanumeric()) && !piece.is_empty();
            let core = normalize(piece);
            match (lead && !core.is_empty(), trail && !core.is_empty()) {
                (true, true) => format!("_{core}_"),
                (true, false) => format!("_{core}"),
                (false, true) => format!("{core}_"),
                (false, false) => core,
            }
        })
        .collect::<Vec<_>>()
        .join("*")
}

pub(crate) fn tokens(name: &str) -> Vec<&str> {
    name.split('_').filter(|t| !t.is_empty()).collect()
}

fn contains_run(haystack: &[&str], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|w| w.iter().zip(needle).all(|(a, b)| *a == b))
}

/// `*` matches any run of characters, everything else itself.
pub(crate) fn glob(pattern: &str, text: &str) -> bool {
    let pieces: Vec<&str> = pattern.split('*').collect();
    let [first, middle @ .., last] = pieces.as_slice() else {
        return pattern == text;
    };
    if pieces.len() == 1 {
        return pattern == text;
    }
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    for piece in middle {
        match rest.find(piece) {
            Some(at) => rest = &rest[at + piece.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_should_normalize_case_camel_and_separators() {
        assert_eq!(normalize("sendMessage"), "send_message");
        assert_eq!(normalize("Send-Message"), "send_message");
        assert_eq!(normalize("slack.send__message "), "slack_send_message");
        assert_eq!(normalize("query-docs"), "query_docs");
        assert_eq!(normalize("plugin:slack:slack"), "plugin_slack_slack");
        assert_eq!(normalize("HTTPRequest"), "httprequest");
    }

    #[test]
    fn client_prefix_should_be_stripped_only_when_whole() {
        assert_eq!(
            strip_client_prefix("mcp__telegram__send_message"),
            "send_message"
        );
        assert_eq!(strip_client_prefix("mcp__x"), "mcp__x");
        assert_eq!(strip_client_prefix("send_message"), "send_message");
    }

    #[test]
    fn glob_should_anchor_both_ends() {
        assert!(glob("send_*", "send_message"));
        assert!(!glob("send_*", "resend_message"));
        assert!(glob("*_send_message", "slack_send_message"));
        assert!(!glob("*_send_message", "slack_send_message_draft"));
        assert!(glob("*", "anything"));
        assert!(glob("a*b*c", "a_x_b_y_c"));
        assert!(!glob("ab*ba", "aba"));
        assert_eq!(normalize_pattern("*_send_*"), "*_send_*");
        assert_eq!(normalize_pattern("sendMessage*"), "send_message*");
    }
}

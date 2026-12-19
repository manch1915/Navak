//! Secret rules: their file format and the compiled set.

use std::sync::{Arc, LazyLock};

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use regex_automata::{meta::Regex, util::syntax};
use serde::Deserialize;

/// The built-in rules, `rules/default.toml`.
const BUILTIN: &str = include_str!("../rules/default.toml");

/// Compiled size limit of one expression; the built-in ones are far below it.
const REGEX_SIZE_LIMIT: usize = 4 * 1024 * 1024;

/// Why a rules file was not accepted. Errors name the rule and the field, never the
/// text being redacted.
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RulesError {
    /// The file is not valid TOML or does not have the expected fields.
    #[error("rules file is not valid: {0}")]
    Format(String),
    /// An expression of a rule does not compile.
    #[error("rule `{rule}`: {field} does not compile: {message}")]
    Regex {
        /// The rule id, or `allowlist` for the file-wide allowlist.
        rule: String,
        /// Which field holds the expression.
        field: &'static str,
        /// What the expression compiler said.
        message: String,
    },
    /// A rule names a capture group its expression does not have.
    #[error("rule `{rule}`: secret_group {group} does not exist")]
    NoGroup {
        /// The rule id.
        rule: String,
        /// The group asked for.
        group: usize,
    },
    /// A rule has an empty id, or two rules share one.
    #[error("rule id `{0}` is empty or used twice")]
    Id(String),
    /// The keyword prefilter could not be built.
    #[error("keywords: {0}")]
    Keywords(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    allowlist: Option<AllowFile>,
    #[serde(default)]
    rule: Vec<RuleFile>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AllowFile {
    #[serde(default)]
    #[expect(dead_code, reason = "kept in the file for people reading it")]
    description: Option<String>,
    #[serde(default)]
    regexes: Vec<String>,
    #[serde(default)]
    match_regexes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    id: String,
    #[serde(default)]
    #[expect(dead_code, reason = "kept in the file for people reading it")]
    description: Option<String>,
    regex: String,
    #[serde(default)]
    secret_group: Option<usize>,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    entropy: Option<f64>,
    #[serde(default)]
    allowlist: Option<AllowFile>,
}

/// One compiled rule.
#[derive(Clone, Debug)]
pub(crate) struct Rule {
    pub(crate) id: Arc<str>,
    pub(crate) regex: Regex,
    pub(crate) group: usize,
    pub(crate) entropy: f64,
    pub(crate) allow: Vec<Regex>,
    pub(crate) allow_match: Vec<Regex>,
    /// Runs whatever the text holds: the rule has no keywords.
    pub(crate) always: bool,
}

/// A compiled set of secret rules, ready for [`crate::Redactor`].
///
/// The built-in set covers keys of OpenAI, Anthropic, GitHub, GitLab, AWS, Google,
/// Stripe, Slack, Telegram bots, npm and Hugging Face, JSON web tokens, private key
/// blocks, `Bearer` and `Basic` credentials, passwords in URLs and values after names
/// such as `password`, `token` or `API_KEY`.
#[derive(Clone, Debug)]
pub struct Rules {
    pub(crate) rules: Vec<Rule>,
    pub(crate) allow: Vec<Regex>,
    /// Keyword prefilter over every rule's keywords.
    pub(crate) keywords: Option<AhoCorasick>,
    /// For each keyword pattern, the rule it belongs to.
    pub(crate) keyword_rule: Vec<usize>,
    /// The keywords and their rules, kept to rebuild the prefilter on extension.
    kept_keywords: Vec<(String, usize)>,
}

impl Rules {
    /// The built-in rules.
    ///
    /// # Errors
    ///
    /// Only if the built-in file is broken, which the crate's tests rule out.
    pub fn builtin() -> Result<Self, RulesError> {
        static COMPILED: LazyLock<Result<Rules, RulesError>> =
            LazyLock::new(|| Rules::from_toml(BUILTIN));
        COMPILED.clone()
    }

    /// No rules at all: a [`crate::Redactor`] with these masks known values only.
    pub fn empty() -> Self {
        Self {
            rules: Vec::new(),
            allow: Vec::new(),
            keywords: None,
            keyword_rule: Vec::new(),
            kept_keywords: Vec::new(),
        }
    }

    /// Rules read from a TOML text in the format of `rules/default.toml`.
    ///
    /// # Errors
    ///
    /// [`RulesError`] when the text is not valid, an expression does not compile, a
    /// `secret_group` does not exist or an id repeats.
    pub fn from_toml(text: &str) -> Result<Self, RulesError> {
        let file: File =
            toml::from_str(text).map_err(|e| RulesError::Format(e.message().to_owned()))?;
        let mut set = Self {
            rules: Vec::new(),
            allow: Vec::new(),
            keywords: None,
            keyword_rule: Vec::new(),
            kept_keywords: Vec::new(),
        };
        set.add(file)?;
        Ok(set)
    }

    /// Adds the rules of another TOML text after the present ones (an owner's own rules
    /// next to the built-in ones). Its file-wide allowlist applies to every rule.
    ///
    /// # Errors
    ///
    /// As [`Rules::from_toml`]; on error the set is unchanged.
    pub fn extend_from_toml(&mut self, text: &str) -> Result<(), RulesError> {
        let file: File =
            toml::from_str(text).map_err(|e| RulesError::Format(e.message().to_owned()))?;
        let mut copy = Self {
            rules: Vec::new(),
            allow: Vec::new(),
            keywords: None,
            keyword_rule: Vec::new(),
            kept_keywords: Vec::new(),
        };
        // Compile the new part alone first so a failure leaves `self` as it was.
        copy.add(file)?;
        for rule in &copy.rules {
            if self.rules.iter().any(|r| r.id == rule.id) {
                return Err(RulesError::Id(rule.id.to_string()));
            }
        }
        let offset = self.rules.len();
        let keywords: Vec<(String, usize)> = self
            .kept_keywords
            .iter()
            .cloned()
            .chain(
                copy.kept_keywords
                    .iter()
                    .map(|(k, r)| (k.clone(), r + offset)),
            )
            .collect();
        self.rules.append(&mut copy.rules);
        self.allow.append(&mut copy.allow);
        self.set_keywords(keywords)
    }

    /// Ids of the rules, in order.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().map(|r| &*r.id)
    }

    /// Number of rules.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Whether there are no rules.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    fn add(&mut self, file: File) -> Result<(), RulesError> {
        if let Some(allow) = file.allowlist {
            self.allow = compile_all("allowlist", "allowlist.regexes", &allow.regexes)?;
        }
        let mut keywords = Vec::new();
        for raw in file.rule {
            if raw.id.trim().is_empty() || self.rules.iter().any(|r| *r.id == *raw.id) {
                return Err(RulesError::Id(raw.id));
            }
            let regex = compile(&raw.id, "regex", &raw.regex)?;
            let groups = regex.captures_len();
            let group = raw.secret_group.unwrap_or(if groups > 1 { 1 } else { 0 });
            if group >= groups {
                return Err(RulesError::NoGroup {
                    rule: raw.id,
                    group,
                });
            }
            let allow = raw.allowlist.unwrap_or_default();
            let index = self.rules.len();
            keywords.extend(
                raw.keywords
                    .iter()
                    .filter(|k| !k.is_empty())
                    .map(|k| (k.clone(), index)),
            );
            self.rules.push(Rule {
                regex,
                group,
                entropy: raw.entropy.unwrap_or(0.0),
                allow: compile_all(&raw.id, "allowlist.regexes", &allow.regexes)?,
                allow_match: compile_all(&raw.id, "allowlist.match_regexes", &allow.match_regexes)?,
                always: raw.keywords.iter().all(String::is_empty),
                id: Arc::from(raw.id),
            });
        }
        self.set_keywords(keywords)
    }

    fn set_keywords(&mut self, keywords: Vec<(String, usize)>) -> Result<(), RulesError> {
        if keywords.is_empty() {
            self.keywords = None;
            self.keyword_rule = Vec::new();
            self.kept_keywords = Vec::new();
            return Ok(());
        }
        let ac = AhoCorasickBuilder::new()
            .ascii_case_insensitive(true)
            .match_kind(MatchKind::Standard)
            .build(keywords.iter().map(|(k, _)| k.as_str()))
            .map_err(|e| RulesError::Keywords(e.to_string()))?;
        self.keywords = Some(ac);
        self.keyword_rule = keywords.iter().map(|(_, r)| *r).collect();
        self.kept_keywords = keywords;
        Ok(())
    }

    /// Which rules may match `text`: those without keywords and those with a keyword in
    /// the text.
    pub(crate) fn candidates(&self, text: &str) -> Vec<bool> {
        let mut wanted: Vec<bool> = self.rules.iter().map(|r| r.always).collect();
        if let Some(ac) = &self.keywords {
            let mut left = wanted.iter().filter(|w| !**w).count();
            for hit in ac.find_overlapping_iter(text) {
                if left == 0 {
                    break;
                }
                if let Some(&rule) = self.keyword_rule.get(hit.pattern().as_usize())
                    && let Some(slot) = wanted.get_mut(rule)
                    && !*slot
                {
                    *slot = true;
                    left -= 1;
                }
            }
        }
        wanted
    }
}

fn compile(rule: &str, field: &'static str, pattern: &str) -> Result<Regex, RulesError> {
    // Captures use the same UTF-8 syntax and leftmost-first search. Omitting the
    // optional one-pass DFA keeps the compiled rule set smaller in each process.
    let config = Regex::config()
        .match_kind(regex_automata::MatchKind::LeftmostFirst)
        .utf8_empty(true)
        .nfa_size_limit(Some(REGEX_SIZE_LIMIT))
        .hybrid_cache_capacity(2 * 1024 * 1024)
        .onepass(false);
    Regex::builder()
        .configure(config)
        .syntax(syntax::Config::new().utf8(true))
        .build(pattern)
        .map_err(|error| {
            let message = match (error.size_limit(), error.syntax_error()) {
                (Some(limit), _) => format!("Compiled regex exceeds size limit of {limit} bytes."),
                (_, Some(syntax)) => syntax.to_string(),
                _ => error.to_string(),
            };
            RulesError::Regex {
                rule: rule.to_owned(),
                field,
                message,
            }
        })
}

fn compile_all(
    rule: &str,
    field: &'static str,
    patterns: &[String],
) -> Result<Vec<Regex>, RulesError> {
    patterns.iter().map(|p| compile(rule, field, p)).collect()
}

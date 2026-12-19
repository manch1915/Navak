//! Rules as data: the TOML format, its checks and the compiled rule set.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use crate::{Class, Shell};

const DEFAULT_RULES: &str = include_str!("../rules/default.toml");

/// Largest rule file that is read.
pub(crate) const MAX_RULES_BYTES: usize = 1024 * 1024;
/// Most rules and program entries in one file.
pub(crate) const MAX_ENTRIES: usize = 2000;
/// Longest rule id.
pub(crate) const MAX_ID_LEN: usize = 64;

/// A rule file could not be used. The text of commands and examples is never included.
#[derive(Debug, thiserror::Error)]
pub enum RulesError {
    /// The file is larger than the limit.
    #[error("the rule file is {size} bytes, the limit is {limit}")]
    TooLarge {
        /// Size of the file.
        size: usize,
        /// The limit.
        limit: usize,
    },
    /// The file is not valid TOML or does not follow the format.
    #[error("the rule file does not follow the format: {message}")]
    Syntax {
        /// What the TOML reader reported.
        message: String,
    },
    /// The `version` field is not one this crate reads.
    #[error("rule file version {found} is not supported, expected 1")]
    Version {
        /// The version in the file.
        found: u32,
    },
    /// The file has more entries than the limit.
    #[error("the rule file has {count} entries, the limit is {limit}")]
    TooMany {
        /// Rules and programs in the file.
        count: usize,
        /// The limit.
        limit: usize,
    },
    /// A rule id is empty, too long or has characters other than `a-z`, `0-9`, `-`, `_`.
    #[error(
        "a rule id is empty, longer than {MAX_ID_LEN} characters or has other characters than a-z, 0-9, - and _"
    )]
    BadId,
    /// A rule breaks one of the format's requirements.
    #[error("rule `{id}`: {problem}")]
    Invalid {
        /// The rule id.
        id: String,
        /// What is wrong.
        problem: &'static str,
    },
    /// Two rules have the same id.
    #[error("rule id `{id}` is used twice")]
    DuplicateRule {
        /// The id.
        id: String,
    },
    /// Two program entries name the same program.
    #[error("program `{name}` has two option lists")]
    DuplicateProgram {
        /// The program name.
        name: String,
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
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesFile {
    version: u32,
    #[serde(default)]
    unsafe_env: Vec<String>,
    #[serde(default, rename = "program")]
    programs: Vec<ProgramDef>,
    #[serde(default, rename = "rule")]
    rules: Vec<RuleDef>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProgramDef {
    names: Vec<String>,
    #[serde(default)]
    value_options: Vec<String>,
    #[serde(default)]
    flags: Vec<String>,
    #[serde(default)]
    unsafe_options: Vec<String>,
    #[serde(default)]
    unsafe_env: Vec<String>,
    #[serde(default)]
    options_anywhere: bool,
    #[serde(default)]
    unsafe_options_anywhere: bool,
    #[serde(default)]
    toolchain_selector: bool,
    #[serde(default)]
    powershell_params: bool,
    #[serde(default)]
    known_subcommands: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleDef {
    id: String,
    class: String,
    programs: Vec<String>,
    #[serde(default)]
    subcommands: Vec<String>,
    #[serde(default)]
    except_subcommands: Vec<String>,
    #[serde(default)]
    exact_subcommand: bool,
    #[serde(default)]
    when_any: Vec<String>,
    #[serde(default)]
    unless_any: Vec<String>,
    #[serde(default)]
    option_values: Option<OptionValuesDef>,
    #[serde(default)]
    target: Option<Target>,
    reason: String,
    #[serde(rename = "match")]
    matches: Vec<Example>,
    not_match: Vec<Example>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionValuesDef {
    names: Vec<String>,
    values: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Example {
    Posix(String),
    Shell { command: String, shell: Shell },
}

impl Example {
    fn parts(&self) -> (&str, Shell) {
        match self {
            Self::Posix(command) => (command, Shell::Posix),
            Self::Shell { command, shell } => (command, *shell),
        }
    }
}

/// Where an argument must point for the rule to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Target {
    /// `host:path`, `user@host:path`, `host::module` or `rsync://`.
    RemoteHostPath,
    /// A URL or host name that is not this machine.
    ExternalUrl,
}

/// How a program reads its options.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProgramSpec {
    pub(crate) value_options: Vec<String>,
    pub(crate) flags: Vec<String>,
    pub(crate) unsafe_options: Vec<String>,
    pub(crate) unsafe_env: Vec<String>,
    /// Options may stand between and after subcommand words (`gh`, `curl`), not only before.
    pub(crate) options_anywhere: bool,
    /// The `unsafe_options` are read after the subcommand too: Cargo takes its global
    /// options (`--config`) anywhere.
    pub(crate) unsafe_options_anywhere: bool,
    /// A first word `+name` picks the Rustup toolchain and is not the subcommand.
    pub(crate) toolchain_selector: bool,
    /// PowerShell parameters: any case, any unambiguous prefix, `-Name:value`.
    pub(crate) powershell_params: bool,
    /// Every subcommand the program has, lower case; empty when not listed. A first word
    /// outside the list may be something the user defined (a git alias).
    pub(crate) known_subcommands: Vec<String>,
}

impl ProgramSpec {
    /// Options of a program no file describes: they may stand anywhere.
    pub(crate) fn unknown_program() -> Self {
        Self {
            options_anywhere: true,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct OptionValues {
    pub(crate) names: Vec<String>,
    pub(crate) values: Vec<String>,
}

/// One compiled rule.
#[derive(Debug, Clone)]
pub(crate) struct Rule {
    pub(crate) id: String,
    pub(crate) class: Class,
    /// Each alternative is a sequence of subcommand words, lower case.
    pub(crate) subcommands: Vec<Vec<String>>,
    pub(crate) except_subcommands: Vec<String>,
    /// The subcommand must be every word that is not an option: `git remote` and
    /// `git remote -v`, not `git remote add x y`.
    pub(crate) exact_subcommand: bool,
    pub(crate) when_any: Vec<String>,
    pub(crate) unless_any: Vec<String>,
    pub(crate) option_values: Option<OptionValues>,
    pub(crate) target: Option<Target>,
}

/// A set of classification rules: the built-in file, optionally extended by the owner's.
///
/// Rules only add: when several rules match, the strictest class wins, so an added `safe`
/// rule cannot make a command that a built-in rule calls outward safe.
#[derive(Debug, Clone)]
pub struct RuleSet {
    pub(crate) programs: HashMap<String, ProgramSpec>,
    pub(crate) rules: Vec<Rule>,
    pub(crate) by_program: HashMap<String, Vec<usize>>,
    /// Environment variable prefixes that keep any program from being `safe`, upper case.
    pub(crate) unsafe_env: Vec<String>,
}

impl RuleSet {
    /// The built-in rules from `rules/default.toml`, with their examples checked.
    pub fn builtin() -> Result<Self, RulesError> {
        Self::from_toml(DEFAULT_RULES)
    }

    /// Rules from one TOML file alone, with their examples checked.
    pub fn from_toml(text: &str) -> Result<Self, RulesError> {
        let empty = Self {
            programs: HashMap::new(),
            rules: Vec::new(),
            by_program: HashMap::new(),
            unsafe_env: Vec::new(),
        };
        empty.with_rules(text)
    }

    /// This set plus the rules of another TOML file (the owner's), with the new examples
    /// checked against the combined set.
    pub fn with_rules(mut self, text: &str) -> Result<Self, RulesError> {
        if text.len() > MAX_RULES_BYTES {
            return Err(RulesError::TooLarge {
                size: text.len(),
                limit: MAX_RULES_BYTES,
            });
        }
        let file: RulesFile = toml::from_str(text).map_err(|e| RulesError::Syntax {
            message: e.message().to_owned(),
        })?;
        if file.version != 1 {
            return Err(RulesError::Version {
                found: file.version,
            });
        }
        let count = file.programs.len() + file.rules.len();
        if count > MAX_ENTRIES || self.rules.len() + count > MAX_ENTRIES * 2 {
            return Err(RulesError::TooMany {
                count,
                limit: MAX_ENTRIES,
            });
        }

        self.unsafe_env
            .extend(file.unsafe_env.iter().map(|e| e.to_uppercase()));
        for def in file.programs {
            let spec = ProgramSpec {
                value_options: def.value_options,
                flags: def.flags,
                unsafe_options: def.unsafe_options,
                unsafe_env: def.unsafe_env.iter().map(|e| e.to_uppercase()).collect(),
                options_anywhere: def.options_anywhere,
                unsafe_options_anywhere: def.unsafe_options_anywhere,
                toolchain_selector: def.toolchain_selector,
                powershell_params: def.powershell_params,
                known_subcommands: def
                    .known_subcommands
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect(),
            };
            for name in def.names {
                let name = name.to_lowercase();
                if self.programs.contains_key(&name) {
                    return Err(RulesError::DuplicateProgram { name });
                }
                self.programs.insert(name, spec.clone());
            }
        }

        let mut ids: HashSet<String> = self.rules.iter().map(|r| r.id.clone()).collect();
        let mut examples: Vec<(usize, Vec<Example>, Vec<Example>)> = Vec::new();
        for def in file.rules {
            let rule = compile_rule(&def)?;
            if !ids.insert(rule.id.clone()) {
                return Err(RulesError::DuplicateRule { id: rule.id });
            }
            let index = self.rules.len();
            for program in &def.programs {
                self.by_program
                    .entry(program.to_lowercase())
                    .or_default()
                    .push(index);
            }
            self.rules.push(rule);
            examples.push((index, def.matches, def.not_match));
        }

        for (index, matches, not_match) in examples {
            let id = &self.rules[index].id;
            let class = &self.rules[index].class;
            for (n, example) in matches.iter().enumerate() {
                let (command, shell) = example.parts();
                if !self.gives(command, shell, id, class) {
                    return Err(RulesError::Example {
                        id: id.clone(),
                        list: "match",
                        index: n,
                    });
                }
            }
            for (n, example) in not_match.iter().enumerate() {
                let (command, shell) = example.parts();
                if self.fires(command, shell, id) {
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

    /// Whether the rule fires on some part of the command and that part has the rule's
    /// class (a stricter rule did not override it).
    fn gives(&self, command: &str, shell: Shell, id: &str, class: &Class) -> bool {
        self.classify(command, shell)
            .parts
            .iter()
            .any(|p| p.matched.iter().any(|m| m == id) && p.class == *class)
    }

    /// Whether the rule fires on some part of the command.
    fn fires(&self, command: &str, shell: Shell, id: &str) -> bool {
        self.classify(command, shell)
            .parts
            .iter()
            .any(|p| p.matched.iter().any(|m| m == id))
    }

    /// Ids of all rules, in the order they were loaded.
    pub fn rule_ids(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().map(|r| r.id.as_str())
    }

    pub(crate) fn spec(&self, program: &str) -> Option<&ProgramSpec> {
        self.programs.get(program)
    }

    pub(crate) fn rules_for(&self, program: &str) -> impl Iterator<Item = &Rule> {
        self.by_program
            .get(program)
            .into_iter()
            .flatten()
            .filter_map(|&i| self.rules.get(i))
    }
}

pub(crate) fn parse_class(id: &str, name: &str) -> Result<Class, RulesError> {
    let class = match name {
        "safe" => Class::Safe,
        "git_push" => Class::GitPush,
        "pull_request" => Class::PullRequest,
        "publish" => Class::Publish,
        "deploy" => Class::Deploy,
        "message" => Class::Message,
        "post" => Class::Post,
        "comment" => Class::Comment,
        "unknown" => {
            return Err(RulesError::Invalid {
                id: id.to_owned(),
                problem: "`unknown` is what no rule gives; a rule cannot name it",
            });
        }
        other => {
            if other.is_empty()
                || other.len() > MAX_ID_LEN
                || !other
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(RulesError::Invalid {
                    id: id.to_owned(),
                    problem: "a class name has only a-z, 0-9 and _",
                });
            }
            Class::Other(other.to_owned())
        }
    };
    Ok(class)
}

fn compile_rule(def: &RuleDef) -> Result<Rule, RulesError> {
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
    if def.programs.is_empty() || def.programs.iter().any(|p| p.trim().is_empty()) {
        return Err(invalid("`programs` must name at least one program"));
    }
    if def.matches.is_empty() || def.not_match.is_empty() {
        return Err(invalid(
            "a rule needs at least one `match` and one `not_match` example",
        ));
    }
    if def.reason.trim().is_empty() {
        return Err(invalid("`reason` is empty"));
    }
    let subcommands: Vec<Vec<String>> = def
        .subcommands
        .iter()
        .map(|s| {
            s.split_whitespace()
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
        })
        .collect();
    if subcommands.iter().any(Vec::is_empty) {
        return Err(invalid("an entry of `subcommands` is empty"));
    }
    if def.exact_subcommand && subcommands.is_empty() {
        return Err(invalid("`exact_subcommand` needs `subcommands`"));
    }
    if def
        .when_any
        .iter()
        .chain(&def.unless_any)
        .any(|o| o.is_empty() || o == "*")
    {
        return Err(invalid("an option pattern is empty"));
    }
    let option_values = match &def.option_values {
        Some(ov) if ov.names.is_empty() || ov.values.is_empty() => {
            return Err(invalid("`option_values` needs names and values"));
        }
        Some(ov) => Some(OptionValues {
            names: ov.names.clone(),
            values: ov.values.iter().map(|v| v.to_lowercase()).collect(),
        }),
        None => None,
    };
    if class == Class::Safe && (def.target.is_some() || !def.when_any.is_empty()) {
        return Err(invalid(
            "a `safe` rule lists what makes a command unsafe in `unless_any`, not `when_any` or `target`",
        ));
    }
    Ok(Rule {
        id: id.clone(),
        class,
        subcommands,
        except_subcommands: def
            .except_subcommands
            .iter()
            .map(|s| s.to_lowercase())
            .collect(),
        exact_subcommand: def.exact_subcommand,
        when_any: def.when_any.clone(),
        unless_any: def.unless_any.clone(),
        option_values,
        target: def.target,
    })
}

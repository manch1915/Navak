//! The owner's tool rules as one kept file, rule by rule.
//!
//! [`PolicySet::with_toml`] takes a file whole or not at all, which is right for a file
//! being saved. A file already kept is read differently: each rule stands on its own, so
//! one rule whose examples no longer hold (after a change of the classifier rules, or an
//! edit by hand) does not take the others down with it. Such a rule does not act and is
//! listed with its problem; its text is kept as written, so it can be fixed.
//!
//! What does not change: a file that is not TOML, has another `version` or is too large
//! is refused whole, and a text being saved ([`OwnerRules::upsert`]) is checked whole,
//! examples included.

use serde::Deserialize;
use toml::{Table, Value};

use crate::policy::{PolicyRule, PolicySet, Source};
use crate::policy_file::{PolicyError, RuleDef, check_examples, compile, to_def};
use crate::rules::{MAX_ENTRIES, MAX_RULES_BYTES};
use crate::{McpRuleSet, RuleSet};

/// One rule of the owner's file, as written, and whether it acts.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnerRule {
    raw: Table,
    id: Option<String>,
    outcome: Result<PolicyRule, String>,
}

impl OwnerRule {
    /// The rule's id, when it has a readable one.
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// The rule, when it acts.
    pub fn rule(&self) -> Option<&PolicyRule> {
        self.outcome.as_ref().ok()
    }

    /// Why the rule does not act. Never carries the text of a command, a path or an
    /// argument of the rule.
    pub fn problem(&self) -> Option<&str> {
        self.outcome.as_ref().err().map(String::as_str)
    }

    /// The rule as a file of its own, which [`OwnerRules::upsert`] reads back.
    pub fn text(&self) -> String {
        file_text(std::slice::from_ref(&self.raw)).unwrap_or_default()
    }
}

/// The owner's tool rules in the order of their file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OwnerRules {
    entries: Vec<OwnerRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    version: u32,
    #[serde(default)]
    rule: Vec<Table>,
}

fn read_raw(text: &str) -> Result<Vec<Table>, PolicyError> {
    if text.len() > MAX_RULES_BYTES {
        return Err(PolicyError::TooLarge {
            size: text.len(),
            limit: MAX_RULES_BYTES,
        });
    }
    let file: RawFile = toml::from_str(text).map_err(|e| PolicyError::Syntax {
        message: e.message().to_owned(),
    })?;
    if file.version != 1 {
        return Err(PolicyError::Version {
            found: file.version,
        });
    }
    if file.rule.len() > MAX_ENTRIES {
        return Err(PolicyError::TooMany {
            count: file.rule.len(),
            limit: MAX_ENTRIES,
        });
    }
    Ok(file.rule)
}

/// Reads one rule table: compiled and its examples run.
fn read_rule(raw: &Table, commands: &RuleSet, mcp: &McpRuleSet) -> Result<PolicyRule, PolicyError> {
    let def: RuleDef = Value::Table(raw.clone())
        .try_into()
        .map_err(|e: toml::de::Error| PolicyError::Syntax {
            message: e.message().to_owned(),
        })?;
    let rule = compile(def, Source::Owner)?;
    check_examples(&rule, commands, mcp)?;
    Ok(rule)
}

fn raw_id(raw: &Table) -> Option<String> {
    raw.get("id").and_then(Value::as_str).map(str::to_owned)
}

fn file_text(rules: &[Table]) -> Result<String, PolicyError> {
    let mut file = Table::new();
    file.insert("version".to_owned(), Value::Integer(1));
    file.insert(
        "rule".to_owned(),
        Value::Array(rules.iter().cloned().map(Value::Table).collect()),
    );
    toml::to_string(&file).map_err(|e| PolicyError::Write {
        message: e.to_string(),
    })
}

impl OwnerRules {
    /// No rules.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Reads a kept file rule by rule. The file as a whole must be TOML of version 1
    /// within the size and count limits; each rule then acts or is listed as broken on its
    /// own: a rule that breaks the format, fails one of its examples, or repeats an id
    /// (of an earlier rule or of a rule in `base`) does not act.
    pub fn parse(
        text: &str,
        base: &PolicySet,
        commands: &RuleSet,
        mcp: &McpRuleSet,
    ) -> Result<Self, PolicyError> {
        let mut out = Self::default();
        for raw in read_raw(text)? {
            let id = raw_id(&raw);
            let taken = id.as_deref().is_some_and(|id| {
                base.rules.iter().any(|r| r.id == id)
                    || out.entries.iter().any(|e| e.id() == Some(id))
            });
            let outcome = if taken {
                Err(PolicyError::DuplicateRule {
                    id: id.clone().unwrap_or_default(),
                }
                .to_string())
            } else {
                read_rule(&raw, commands, mcp).map_err(|e| e.to_string())
            };
            out.entries.push(OwnerRule { raw, id, outcome });
        }
        Ok(out)
    }

    /// Every rule, those that act and those that do not.
    pub fn entries(&self) -> &[OwnerRule] {
        &self.entries
    }

    /// `base` and the rules that act.
    pub fn policy(&self, base: &PolicySet) -> PolicySet {
        let mut set = base.clone();
        set.rules
            .extend(self.entries.iter().filter_map(|e| e.rule().cloned()));
        set
    }

    /// These rules with those of `text` added; a rule whose id is already here takes its
    /// place. `text` is checked whole, examples included: on any error nothing changes.
    /// The ids of the rules of `text`, in its order.
    pub fn upsert(
        &self,
        text: &str,
        base: &PolicySet,
        commands: &RuleSet,
        mcp: &McpRuleSet,
    ) -> Result<(Self, Vec<String>), PolicyError> {
        let mut fresh = Vec::new();
        for raw in read_raw(text)? {
            let rule = read_rule(&raw, commands, mcp)?;
            if base.rules.iter().any(|r| r.id == rule.id)
                || fresh
                    .iter()
                    .any(|(r, _): &(PolicyRule, Table)| r.id == rule.id)
            {
                return Err(PolicyError::DuplicateRule { id: rule.id });
            }
            fresh.push((rule, raw));
        }
        let mut out = self.clone();
        let mut ids = Vec::new();
        for (rule, raw) in fresh {
            ids.push(rule.id.clone());
            let entry = OwnerRule {
                raw,
                id: Some(rule.id.clone()),
                outcome: Ok(rule),
            };
            match out.entries.iter().position(|e| e.id == entry.id) {
                Some(at) => out.entries[at] = entry,
                None => out.entries.push(entry),
            }
        }
        if out.entries.len() > MAX_ENTRIES {
            return Err(PolicyError::TooMany {
                count: out.entries.len(),
                limit: MAX_ENTRIES,
            });
        }
        Ok((out, ids))
    }

    /// These rules with `rules` added the same way as [`OwnerRules::upsert`] adds a text.
    pub fn add_rules(
        &self,
        rules: &[PolicyRule],
        base: &PolicySet,
        commands: &RuleSet,
        mcp: &McpRuleSet,
    ) -> Result<(Self, Vec<String>), PolicyError> {
        let tables = rules
            .iter()
            .map(|rule| match Value::try_from(to_def(rule)) {
                Ok(Value::Table(table)) => Ok(table),
                Ok(_) => Err(PolicyError::Write {
                    message: "a rule is not a table".to_owned(),
                }),
                Err(e) => Err(PolicyError::Write {
                    message: e.to_string(),
                }),
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.upsert(&file_text(&tables)?, base, commands, mcp)
    }

    /// These rules without the one named `id`; `None` when there is none.
    pub fn remove(&self, id: &str) -> Option<Self> {
        let at = self.entries.iter().position(|e| e.id() == Some(id))?;
        let mut out = self.clone();
        out.entries.remove(at);
        Some(out)
    }

    /// The file: every rule as written, broken ones included.
    pub fn to_toml(&self) -> Result<String, PolicyError> {
        let raws: Vec<Table> = self.entries.iter().map(|e| e.raw.clone()).collect();
        file_text(&raws)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{Action, Scope, ToolTarget};
    use crate::policy_match::{ArgPattern, CommandPattern};

    fn classifiers() -> (RuleSet, McpRuleSet) {
        (
            RuleSet::builtin().unwrap_or_else(|e| panic!("{e}")),
            McpRuleSet::builtin().unwrap_or_else(|e| panic!("{e}")),
        )
    }

    const GOOD: &str = "version = 1\n[[rule]]\nid = 'deny-force'\naction = 'deny'\ntool = 'Bash'\ncommand = 'git push --force'\nmatch = ['git push --force origin main']\n";
    const BROKEN: &str = "[[rule]]\nid = 'allow-status'\naction = 'allow'\ntool = 'Bash'\ncommand = 'git status'\nmatch = ['git log']\n";

    #[test]
    fn a_rule_whose_example_fails_should_not_act_and_the_others_should() {
        let (commands, mcp) = classifiers();
        let base = PolicySet::empty();
        let text = format!("{GOOD}{BROKEN}");

        let rules =
            OwnerRules::parse(&text, &base, &commands, &mcp).unwrap_or_else(|e| panic!("{e}"));

        let ids: Vec<_> = rules
            .policy(&base)
            .rules()
            .iter()
            .map(|r| r.id.clone())
            .collect();
        assert_eq!(ids, ["deny-force"]);
        let broken = &rules.entries()[1];
        assert_eq!(broken.id(), Some("allow-status"));
        let problem = broken.problem().unwrap_or_default();
        assert!(problem.contains("example 0"), "{problem}");
        assert!(!problem.contains("git log"), "{problem}");
        // The broken rule is kept as written.
        let back = OwnerRules::parse(&rules.to_toml().unwrap_or_default(), &base, &commands, &mcp)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(back, rules);
    }

    #[test]
    fn a_repeated_id_should_leave_the_second_rule_broken() {
        let (commands, mcp) = classifiers();
        let base = PolicySet::builtin().unwrap_or_else(|e| panic!("{e}"));
        let text = format!(
            "{GOOD}[[rule]]\nid = 'deny-force'\naction = 'deny'\ntool = 'Bash'\n[[rule]]\nid = 'outward-ask'\naction = 'deny'\ntool = 'Write'\n"
        );

        let rules =
            OwnerRules::parse(&text, &base, &commands, &mcp).unwrap_or_else(|e| panic!("{e}"));

        let acting: Vec<_> = rules.entries().iter().map(|e| e.rule().is_some()).collect();
        assert_eq!(acting, [true, false, false]);
    }

    #[test]
    fn a_file_that_is_not_toml_should_be_refused_whole() {
        let (commands, mcp) = classifiers();
        for text in [
            "version = 1\n[[rule]\n",
            "version = 2\n",
            "version = 1\nrule = 3\n",
        ] {
            assert!(
                OwnerRules::parse(text, &PolicySet::empty(), &commands, &mcp).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn a_saved_text_should_be_checked_whole_and_replace_rules_of_the_same_id() {
        let (commands, mcp) = classifiers();
        let base = PolicySet::empty();
        let (rules, ids) = OwnerRules::empty()
            .upsert(GOOD, &base, &commands, &mcp)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ids, ["deny-force"]);

        let failing = format!("{GOOD}{BROKEN}").replace("deny-force", "other");
        assert!(rules.upsert(&failing, &base, &commands, &mcp).is_err());
        let ask = GOOD.replace("'deny'", "'ask'");
        let (rules, _) = rules
            .upsert(&ask, &base, &commands, &mcp)
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(rules.entries().len(), 1);
        assert_eq!(
            rules.entries()[0].rule().map(|r| r.action),
            Some(Action::Ask)
        );
        assert!(
            rules
                .remove("deny-force")
                .is_some_and(|r| r.entries().is_empty())
        );
        assert!(rules.remove("missing").is_none());
    }

    #[test]
    fn added_rules_should_read_back_as_the_same_rules() {
        let (commands, mcp) = classifiers();
        let base = PolicySet::empty();
        let rule = PolicyRule {
            id: "remember-1".to_owned(),
            action: Action::Allow,
            target: ToolTarget::Tool("bash".to_owned()),
            pattern: Some(ArgPattern::Command(
                CommandPattern::parse("cargo build", false).unwrap_or_else(|e| panic!("{e}")),
            )),
            scope: Scope::Session("s1".to_owned()),
            source: Source::Remembered,
            expires_at: None,
            note: None,
            matches: Vec::new(),
            not_match: Vec::new(),
        };

        let (rules, ids) = OwnerRules::empty()
            .add_rules(std::slice::from_ref(&rule), &base, &commands, &mcp)
            .unwrap_or_else(|e| panic!("{e}"));
        let again = rules
            .add_rules(std::slice::from_ref(&rule), &base, &commands, &mcp)
            .unwrap_or_else(|e| panic!("{e}"))
            .0;

        assert_eq!(ids, ["remember-1"]);
        assert_eq!(rules.entries()[0].rule(), Some(&rule));
        assert_eq!(again.entries().len(), 1);
        let back = OwnerRules::parse(&rules.to_toml().unwrap_or_default(), &base, &commands, &mcp)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(back.entries()[0].rule(), Some(&rule));
    }
}

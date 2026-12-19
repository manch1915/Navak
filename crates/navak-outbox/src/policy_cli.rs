//! What the agent CLIs can cut off themselves, derived from the `deny` rules.
//!
//! Navak decides every request and every shell command it sees (the permission point and
//! the hook). Some calls it never sees: a tool the hook does not watch, in a mode where the
//! agent does not ask. For those, the denials that a CLI can enforce on its own go to it at
//! start: Claude Code's `permissions.deny` (in the settings Navak gives with `--settings`),
//! Codex's `-c` keys. Only `deny` rules are passed, and only in a form the CLI reads the
//! same way or wider; a rule that cannot be written so stays with Navak alone.
//!
//! Nothing here is ever written to the owner's own CLI settings.

use crate::policy::{Action, Context, PolicyRule, PolicySet, ToolTarget};
use crate::policy_match::ArgPattern;

/// Claude Code tool names by canonical name, for tools a rule can name without a pattern.
fn claude_tools(canonical: &str) -> &'static [&'static str] {
    match canonical {
        "bash" => &["Bash", "PowerShell", "Monitor"],
        "read" => &["Read"],
        "edit" => &["Edit", "MultiEdit"],
        "write" => &["Write"],
        "notebookedit" => &["NotebookEdit"],
        "glob" => &["Glob"],
        "grep" => &["Grep"],
        "webfetch" => &["WebFetch"],
        "websearch" => &["WebSearch"],
        _ => &[],
    }
}

fn denying<'a>(
    set: &'a PolicySet,
    context: &'a Context<'_>,
) -> impl Iterator<Item = &'a PolicyRule> {
    set.rules()
        .iter()
        .filter(move |r| r.action == Action::Deny && r.active(context))
}

/// Claude Code's `permissions.deny` entries for the rules that deny in `context`, sorted
/// and without repeats.
///
/// - a tool without a pattern: the tool (`Bash` also as `PowerShell` and `Monitor`);
/// - a shell command pattern without options: `Bash(prog words)` and `Bash(prog words *)`
///   (only the first for an exact pattern), and the same for `PowerShell`. Claude Code
///   matches the text as written, so `git -C . push` escapes it; the hook still holds it.
/// - anything else (paths, argument fields, MCP tools, classes): not passed.
pub fn claude_deny_rules(set: &PolicySet, context: &Context<'_>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for rule in denying(set, context) {
        let ToolTarget::Tool(tool) = &rule.target else {
            continue;
        };
        match &rule.pattern {
            None => out.extend(claude_tools(tool).iter().map(|t| (*t).to_owned())),
            Some(ArgPattern::Command(pattern)) if tool == "bash" && pattern.options.is_empty() => {
                let mut words = vec![pattern.program.clone()];
                words.extend(pattern.words.iter().cloned());
                let text = words.join(" ");
                if text.contains(['(', ')']) {
                    continue;
                }
                for shell in ["Bash", "PowerShell"] {
                    out.push(format!("{shell}({text})"));
                    if !pattern.exact {
                        out.push(format!("{shell}({text} *)"));
                    }
                }
            }
            Some(_) => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Codex `-c` values for the rules that deny in `context`: web search off when a rule
/// denies it without a pattern. Nothing else is passed: Codex's command rules come from
/// rule files only, and Navak's hook decides every shell command anyway.
pub fn codex_deny_config(set: &PolicySet, context: &Context<'_>) -> Vec<String> {
    let web_search = denying(set, context).any(|rule| {
        rule.pattern.is_none() && matches!(&rule.target, ToolTarget::Tool(t) if t == "websearch")
    });
    if web_search {
        vec!["web_search=\"disabled\"".to_owned()]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{McpRuleSet, RuleSet};

    fn set(text: &str) -> PolicySet {
        let commands = RuleSet::builtin().unwrap();
        let mcp = McpRuleSet::builtin().unwrap();
        PolicySet::builtin()
            .unwrap()
            .with_toml(text, &commands, &mcp)
            .unwrap()
    }

    fn context<'a>(agent: &'a str, session: Option<&'a str>) -> Context<'a> {
        Context {
            agent,
            project: Some("C:/Projects/app"),
            session,
            now: 1_800_000_000,
        }
    }

    const RULES: &str = "version = 1\n\
        [[rule]]\nid = 'd-push'\naction = 'deny'\ntool = 'Bash'\ncommand = 'git push'\n\
        [[rule]]\nid = 'd-force'\naction = 'deny'\ntool = 'Bash'\ncommand = 'git push --force'\n\
        [[rule]]\nid = 'd-exact'\naction = 'deny'\ntool = 'Bash'\ncommand = 'cargo publish'\nexact = true\n\
        [[rule]]\nid = 'd-web'\naction = 'deny'\ntool = 'WebFetch'\n\
        [[rule]]\nid = 'd-search'\naction = 'deny'\ntool = 'WebSearch'\nscope = { agent = 'codex' }\n\
        [[rule]]\nid = 'd-path'\naction = 'deny'\ntool = 'Read'\npath = 'secrets/**'\n\
        [[rule]]\nid = 'd-mcp'\naction = 'deny'\nmcp = 'telegram/send_message'\n\
        [[rule]]\nid = 'd-session'\naction = 'deny'\ntool = 'Write'\nscope = { session = 's2' }\n\
        [[rule]]\nid = 'd-old'\naction = 'deny'\ntool = 'Grep'\nexpires = 2020-01-01T00:00:00Z\n\
        [[rule]]\nid = 'q-test'\naction = 'ask'\ntool = 'Bash'\ncommand = 'cargo test'\n\
        [[rule]]\nid = 'a-build'\naction = 'allow'\ntool = 'Bash'\ncommand = 'cargo build'\n";

    #[test]
    fn claude_should_get_only_denials_it_can_read_in_scope() {
        let rules = set(RULES);

        assert_eq!(
            claude_deny_rules(&rules, &context("claude", Some("s1"))),
            [
                "Bash(cargo publish)",
                "Bash(git push *)",
                "Bash(git push)",
                "PowerShell(cargo publish)",
                "PowerShell(git push *)",
                "PowerShell(git push)",
                "WebFetch",
            ]
        );
        assert!(
            claude_deny_rules(&rules, &context("claude", Some("s2"))).contains(&"Write".to_owned())
        );
    }

    #[test]
    fn codex_should_get_web_search_off_only_when_a_rule_denies_it() {
        let rules = set(RULES);

        assert_eq!(
            codex_deny_config(&rules, &context("codex", None)),
            ["web_search=\"disabled\""]
        );
        assert!(codex_deny_config(&rules, &context("claude", None)).is_empty());
        assert!(codex_deny_config(&set("version = 1\n"), &context("codex", None)).is_empty());
    }
}

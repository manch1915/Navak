//! `navak rules`: the tool rules the engine applies, for checking `rules.*` by hand.

use std::fmt::Write as _;
use std::io::Read as _;
use std::process::ExitCode;

use anyhow::Context as _;
use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{Client, RuleList, RuleOrigin, RuleOutcome, RuleTestResult, TestRule};

use crate::args::{RuleAgent, RulesAction, RulesTestArgs};
use crate::commands::print_json;
use crate::format::table;

/// `navak rules <action>`.
pub(crate) async fn rules(client: &Client, action: RulesAction) -> anyhow::Result<ExitCode> {
    match action {
        RulesAction::List { json } => {
            let list = client.rules_list().await?;
            if json {
                print_json(&list)?;
            } else {
                print!("{}", list_text(&list));
            }
        }
        RulesAction::Save { file } => {
            let text = if file == "-" {
                let mut text = String::new();
                std::io::stdin()
                    .read_to_string(&mut text)
                    .context("could not read the rules from stdin")?;
                text
            } else {
                std::fs::read_to_string(&file).with_context(|| format!("could not read {file}"))?
            };
            let saved = client.rules_save(text).await?;
            println!("saved: {}", saved.ids.join(", "));
        }
        RulesAction::Delete { id } => {
            client.rules_delete(id.clone()).await?;
            println!("{id}: deleted");
        }
        RulesAction::Test(args) => {
            let json = args.json;
            let result = client.rules_test(test_of(args)?).await?;
            if json {
                print_json(&result)?;
            } else {
                print!("{}", test_text(&result));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn test_of(args: RulesTestArgs) -> anyhow::Result<TestRule> {
    let input = match (args.command, args.input) {
        (Some(command), None) => serde_json::json!({ "command": command }),
        (None, Some(input)) => serde_json::from_str(&input).context("--input is not JSON")?,
        _ => anyhow::bail!("give either --command or --input"),
    };
    let agent = match args.agent {
        RuleAgent::Claude => AgentKind::Claude,
        RuleAgent::Codex => AgentKind::Codex,
    };
    let tool = args.tool.unwrap_or_else(|| {
        match agent {
            AgentKind::Claude => "Bash",
            AgentKind::Codex | AgentKind::Other(_) => "commandExecution",
        }
        .to_owned()
    });
    Ok(TestRule {
        agent,
        tool,
        input,
        session_id: args.session.map(SessionId),
        project: args.project,
        lang: args.lang,
    })
}

fn origin_name(origin: RuleOrigin) -> &'static str {
    match origin {
        RuleOrigin::Builtin => "builtin",
        RuleOrigin::Owner => "owner",
        RuleOrigin::Remembered => "remembered",
        RuleOrigin::Other => "other",
    }
}

/// A table of the rules; broken ones say why below it.
pub(crate) fn list_text(list: &RuleList) -> String {
    let mut out = String::new();
    if let Some(problem) = &list.file_problem {
        let _ = writeln!(out, "the rule file is not used: {problem}");
    }
    let rows: Vec<[String; 4]> = list
        .rules
        .iter()
        .map(|rule| {
            [
                rule.id.clone().unwrap_or_else(|| "?".to_owned()),
                rule.action.clone().unwrap_or_else(|| "broken".to_owned()),
                origin_name(rule.origin).to_owned(),
                rule.scope.clone().unwrap_or_else(|| "-".to_owned()),
            ]
        })
        .collect();
    out.push_str(&table(["ID", "ACTION", "FROM", "SCOPE"], &rows));
    for rule in &list.rules {
        if let Some(problem) = &rule.problem {
            let _ = writeln!(
                out,
                "{}: {problem}",
                rule.id.as_deref().unwrap_or("a rule without an id")
            );
        }
    }
    out
}

/// What happens and why.
pub(crate) fn test_text(result: &RuleTestResult) -> String {
    let outcome = match result.outcome {
        RuleOutcome::Allow => "allow",
        RuleOutcome::Ask => "ask",
        RuleOutcome::Show => "show",
        RuleOutcome::Outbox => "outbox",
        RuleOutcome::Deny => "deny",
        RuleOutcome::Other => "other",
    };
    let mut out = outcome.to_owned();
    if let Some(rule) = &result.rule_id {
        let _ = write!(out, " (rule {rule})");
    }
    if let Some(class) = &result.class {
        let _ = write!(out, " [class {class}]");
    }
    let _ = writeln!(out, "\n{}", result.explanation);
    out
}

#[cfg(test)]
mod tests {
    use navak_ipc::RuleInfo;

    use super::*;

    #[test]
    fn a_broken_rule_should_be_listed_with_its_problem() {
        let list = RuleList {
            rules: vec![
                RuleInfo {
                    id: Some("outward-ask".to_owned()),
                    action: Some("ask".to_owned()),
                    origin: RuleOrigin::Builtin,
                    scope: Some("all".to_owned()),
                    text: String::new(),
                    problem: None,
                },
                RuleInfo {
                    id: Some("odd".to_owned()),
                    action: None,
                    origin: RuleOrigin::Owner,
                    scope: None,
                    text: "x".to_owned(),
                    problem: Some(
                        "rule `odd`: example 0 in `match` gives the wrong result".to_owned(),
                    ),
                },
            ],
            file_problem: None,
        };

        let text = list_text(&list);

        assert!(text.contains("outward-ask"), "{text}");
        assert!(text.contains("broken"), "{text}");
        assert!(text.contains("odd: rule `odd`: example 0"), "{text}");
    }

    #[test]
    fn a_test_should_need_a_command_or_an_input() {
        let args = |command: Option<&str>, input: Option<&str>| RulesTestArgs {
            agent: RuleAgent::Codex,
            tool: None,
            command: command.map(str::to_owned),
            input: input.map(str::to_owned),
            session: None,
            project: None,
            lang: None,
            json: false,
        };

        let command = test_of(args(Some("git push"), None)).unwrap();

        assert_eq!(command.tool, "commandExecution");
        assert_eq!(command.input["command"], "git push");
        assert!(test_of(args(None, None)).is_err());
        assert!(test_of(args(Some("a"), Some("{}"))).is_err());
        assert!(test_of(args(None, Some("not json"))).is_err());
    }
}

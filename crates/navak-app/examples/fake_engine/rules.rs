//! The stand-in engine's tool rules (`--rules 1`): `rules.list` answers a
//! made-up set (two built-in rules, the owner's rules with a long one, one
//! remembered from a request card and one broken), `rules.test` answers by
//! the first words of the command, `rules.save` keeps a rule by its id and
//! `rules.delete` drops one. Each change prints a `RULES op=` line with ids
//! only.

use std::sync::{Mutex, PoisonError};

use navak_ipc::{
    Reply, RpcError, RuleInfo, RuleList, RuleOrigin, RuleOutcome, RuleTestResult, RulesSaved,
};

fn rule(id: &str, action: &str, origin: RuleOrigin, scope: &str, body: &str) -> RuleInfo {
    let text = if origin == RuleOrigin::Builtin {
        String::new()
    } else {
        format!(
            "version = 1\n\n[[rule]]\nid = \"{id}\"\naction = \"{action}\"\n{body}\
             match = [\"git push --force origin main\"]\nnot_match = [\"git status\"]\n"
        )
    };
    RuleInfo {
        id: Some(id.to_owned()),
        action: Some(action.to_owned()),
        origin,
        scope: Some(scope.to_owned()),
        text,
        problem: None,
    }
}

fn seed() -> Vec<RuleInfo> {
    let mut broken = rule(
        "deploy-prod",
        "ask",
        RuleOrigin::Owner,
        "all",
        "tool = \"Bash\"\ncommand = \"deploy\"\n",
    );
    broken.problem = Some("example 1 of `match` does not match the pattern".to_owned());
    vec![
        rule("read-only", "allow", RuleOrigin::Builtin, "all", ""),
        rule("outbox-sends", "ask", RuleOrigin::Builtin, "all", ""),
        rule(
            "no-force-push",
            "deny",
            RuleOrigin::Owner,
            "project:C:/Projects/site",
            "tool = \"Bash\"\ncommand = \"git push --force\"\nscope = { project = \"C:/Projects/site\" }\n\
             note = \"force push only by hand\"\n",
        ),
        rule(
            "npm-test",
            "allow",
            RuleOrigin::Remembered,
            "agent:claude",
            "tool = \"Bash\"\ncommand = \"npm test\"\nscope = { agent = \"claude\" }\n",
        ),
        rule(
            "a-rule-with-a-very-long-name-that-does-not-fit-the-row-of-the-list",
            "ask",
            RuleOrigin::Owner,
            "all",
            "tool = \"Bash\"\ncommand = \"cargo publish --registry crates-io --allow-dirty --no-verify\"\n",
        ),
        broken,
    ]
}

/// The rules the stand-in keeps.
pub(crate) struct Rules(Mutex<Vec<RuleInfo>>);

impl Default for Rules {
    fn default() -> Self {
        Self(Mutex::new(seed()))
    }
}

impl Rules {
    /// `rules.list`.
    pub(crate) fn list(&self) -> Reply {
        let rules = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Reply::Rules(RuleList {
            rules,
            file_problem: None,
        })
    }

    /// `rules.test`: deny for a force push, ask for a deploy, allow else.
    pub(crate) fn test(&self, call: &navak_ipc::TestRule) -> Reply {
        let command = call
            .input
            .get("command")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        let (outcome, rule_id, explanation) = if command.starts_with("git push --force") {
            (
                RuleOutcome::Deny,
                Some("no-force-push"),
                "The rule no-force-push refuses a force push in this project.",
            )
        } else if command.starts_with("deploy") {
            (
                RuleOutcome::Ask,
                Some("deploy-prod"),
                "The rule deploy-prod asks before every deploy.",
            )
        } else {
            (
                RuleOutcome::Allow,
                Some("read-only"),
                "Reading commands run without asking.",
            )
        };
        Reply::RuleTest(RuleTestResult {
            outcome,
            rule_id: rule_id.map(str::to_owned),
            class: Some("shell".to_owned()),
            explanation: explanation.to_owned(),
        })
    }

    /// `rules.save`: keeps the rule by the id the text names.
    pub(crate) fn save(&self, text: &str) -> Result<Reply, RpcError> {
        let id = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("id = \""))
            .and_then(|rest| rest.strip_suffix('"'))
            .ok_or_else(|| RpcError::bad_request("the rule has no id"))?
            .to_owned();
        let action = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("action = \""))
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap_or("ask")
            .to_owned();
        let mut rules = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let info = RuleInfo {
            id: Some(id.clone()),
            action: Some(action),
            origin: RuleOrigin::Owner,
            scope: Some("all".to_owned()),
            text: text.to_owned(),
            problem: None,
        };
        match rules.iter_mut().find(|r| r.id.as_deref() == Some(&id)) {
            Some(slot) => *slot = info,
            None => rules.push(info),
        }
        println!("RULES op=save id={id}");
        Ok(Reply::RulesSaved(RulesSaved { ids: vec![id] }))
    }

    /// `rules.delete`.
    pub(crate) fn delete(&self, id: &str) -> Reply {
        let mut rules = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        rules.retain(|r| r.id.as_deref() != Some(id));
        println!("RULES op=delete id={id}");
        Reply::Done
    }
}

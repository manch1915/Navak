//! The tool rules the engine applies: the built-in ones and the owner's, kept in
//! `tool-rules.toml` in Navak's settings folder.
//!
//! The file is read rule by rule ([`navak_outbox::OwnerRules`]): a rule whose examples do
//! not hold, or that breaks the format, does not act and is listed with its problem; the
//! others act. A file that cannot be read at all (not TOML, another version) acts as no
//! owner's rules, which never allows more than without them, and is not overwritten:
//! saving and deleting are refused until it is fixed by hand, so a broken file is never
//! silently replaced by a smaller one.
//!
//! Every change is written to a temporary file and moved over the old one, then
//! announced with `rules.changed`. Neither a command nor a path of a rule reaches the log.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use navak_ipc::{ErrorCode, Event, RpcError, RuleInfo, RuleList, RuleOrigin};
use navak_outbox::{McpRuleSet, OwnerRules, PolicyRule, PolicySet, RuleSet, Scope, Source};

/// The file of the owner's rules, in Navak's settings folder.
pub(crate) const RULES_FILE: &str = "tool-rules.toml";

/// Publishes an event to every client.
pub(crate) type Publish = Arc<dyn Fn(Event) + Send + Sync>;

/// What the rules are now.
#[derive(Debug)]
struct Loaded {
    revision: uuid::Uuid,
    owner: OwnerRules,
    policy: Arc<PolicySet>,
    /// The file could not be read at all: why.
    file_problem: Option<String>,
}

struct Inner {
    /// `None`: kept in memory only (tests).
    path: Option<PathBuf>,
    commands: Option<Arc<RuleSet>>,
    mcp: Option<Arc<McpRuleSet>>,
    builtin: PolicySet,
    state: RwLock<Arc<Loaded>>,
    /// One change at a time: read, change, write, swap.
    write: tokio::sync::Mutex<()>,
    publish: Publish,
}

/// The tool rules. Cheap to clone.
#[derive(Clone)]
pub(crate) struct ToolRules(Arc<Inner>);

impl std::fmt::Debug for ToolRules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRules")
            .field("rules", &self.policy().rules().len())
            .finish_non_exhaustive()
    }
}

fn unavailable(why: &str) -> RpcError {
    RpcError::new(ErrorCode::Unavailable, why.to_owned())
}

impl ToolRules {
    /// The rules of `dir`'s rule file, read now.
    pub(crate) fn load(dir: &Path, publish: Publish) -> Self {
        Self::build(Some(dir.join(RULES_FILE)), publish)
    }

    /// Only the built-in rules, kept in memory; changes are not written anywhere.
    #[cfg(test)]
    pub(crate) fn in_memory() -> Self {
        Self::build(None, Arc::new(|_| {}))
    }

    fn build(path: Option<PathBuf>, publish: Publish) -> Self {
        let commands = match RuleSet::builtin() {
            Ok(rules) => Some(Arc::new(rules)),
            Err(err) => {
                tracing::error!(error = %err, "rules: the command rules did not load; every shell command will be refused");
                None
            }
        };
        let mcp = match McpRuleSet::builtin() {
            Ok(rules) => Some(Arc::new(rules)),
            Err(err) => {
                tracing::error!(error = %err, "rules: the MCP rules did not load");
                None
            }
        };
        // Without the built-in tool rules the owner's still act: the outbox's hold of
        // outward commands does not rest on them.
        let builtin = PolicySet::builtin().unwrap_or_else(|err| {
            tracing::error!(error = %err, "rules: the built-in tool rules did not load");
            PolicySet::empty()
        });
        let text = match &path {
            None => Ok(None),
            Some(path) => match std::fs::read_to_string(path) {
                Ok(text) => Ok(Some(text)),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(format!("the rule file could not be read: {}", err.kind())),
            },
        };
        let loaded = read_loaded(text, &builtin, commands.as_deref(), mcp.as_deref());
        if loaded.file_problem.is_some() {
            tracing::error!(
                "rules: the rule file could not be read; none of the owner's tool rules act"
            );
        }
        let broken = loaded
            .owner
            .entries()
            .iter()
            .filter(|e| e.rule().is_none())
            .count();
        if broken > 0 {
            tracing::warn!(broken, "rules: some of the owner's tool rules do not act");
        }
        Self(Arc::new(Inner {
            path,
            commands,
            mcp,
            builtin,
            state: RwLock::new(Arc::new(loaded)),
            write: tokio::sync::Mutex::new(()),
            publish,
        }))
    }

    fn state(&self) -> Arc<Loaded> {
        Arc::clone(&self.0.state.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// The rules that act now: built-in and the owner's.
    pub(crate) fn policy(&self) -> Arc<PolicySet> {
        Arc::clone(&self.state().policy)
    }

    pub(crate) fn checked_policy(&self) -> Option<(uuid::Uuid, Arc<PolicySet>)> {
        let state = self.state();
        state
            .file_problem
            .is_none()
            .then(|| (state.revision, state.policy.clone()))
    }

    pub(crate) fn at_revision(&self, revision: uuid::Uuid, apply: impl FnOnce()) {
        let state = self.0.state.read().unwrap_or_else(PoisonError::into_inner);
        if state.revision == revision {
            apply();
        }
    }

    /// Keeps the owner's rules current through one nonblocking poll of a permitted write.
    pub(crate) fn with_policy(&self, apply: impl FnOnce(&PolicySet)) {
        let state = self.0.state.read().unwrap_or_else(PoisonError::into_inner);
        if state.file_problem.is_none() {
            apply(&state.policy);
        }
    }

    /// The outbox's command classifier, `None` when it did not load.
    pub(crate) fn commands(&self) -> Option<Arc<RuleSet>> {
        self.0.commands.clone()
    }

    /// The outbox's MCP classifier, `None` when it did not load.
    pub(crate) fn mcp(&self) -> Option<Arc<McpRuleSet>> {
        self.0.mcp.clone()
    }

    /// Every rule, for `rules.list`.
    pub(crate) fn list(&self) -> RuleList {
        let state = self.state();
        let mut rules: Vec<RuleInfo> = self
            .0
            .builtin
            .rules()
            .iter()
            .map(|rule| info_of(rule, String::new(), None))
            .collect();
        for entry in state.owner.entries() {
            rules.push(match entry.rule() {
                Some(rule) => info_of(rule, entry.text(), None),
                None => RuleInfo {
                    id: entry.id().map(str::to_owned),
                    action: None,
                    origin: RuleOrigin::Owner,
                    scope: None,
                    text: entry.text(),
                    problem: entry.problem().map(str::to_owned),
                },
            });
        }
        RuleList {
            rules,
            file_problem: state.file_problem.clone(),
        }
    }

    /// `rules.save`: adds or replaces the rules of `text`, checked whole.
    pub(crate) async fn save(&self, text: &str) -> Result<Vec<String>, RpcError> {
        self.change(|owner, this| {
            let (commands, mcp) = this.classifiers()?;
            owner
                .upsert(text, &this.0.builtin, commands, mcp)
                .map_err(|err| RpcError::bad_request(err.to_string()))
        })
        .await
    }

    /// Keeps rules made by "remember" on a request card.
    pub(crate) async fn remember(&self, rules: &[PolicyRule]) -> Result<Vec<String>, RpcError> {
        self.change(|owner, this| {
            let (commands, mcp) = this.classifiers()?;
            owner
                .add_rules(rules, &this.0.builtin, commands, mcp)
                .map_err(|err| RpcError::bad_request(err.to_string()))
        })
        .await
    }

    /// `rules.delete`: one of the owner's rules, by id.
    pub(crate) async fn delete(&self, id: &str) -> Result<(), RpcError> {
        if self.0.builtin.rules().iter().any(|r| r.id == id) {
            return Err(RpcError::bad_request(
                "a built-in rule cannot be deleted; a rule of the owner's can only make it stricter",
            ));
        }
        self.change(|owner, _| {
            owner
                .remove(id)
                .map(|rest| (rest, vec![id.to_owned()]))
                .ok_or_else(|| {
                    RpcError::not_found(format!("no rule of the owner's is named `{id}`"))
                })
        })
        .await
        .map(|_| ())
    }

    fn classifiers(&self) -> Result<(&RuleSet, &McpRuleSet), RpcError> {
        match (self.0.commands.as_deref(), self.0.mcp.as_deref()) {
            (Some(commands), Some(mcp)) => Ok((commands, mcp)),
            // The examples of a rule cannot be run: nothing is taken.
            _ => Err(unavailable(
                "the outbox's classifier rules did not load, so a tool rule cannot be checked",
            )),
        }
    }

    async fn change(
        &self,
        make: impl FnOnce(&OwnerRules, &Self) -> Result<(OwnerRules, Vec<String>), RpcError>,
    ) -> Result<Vec<String>, RpcError> {
        let _one = self.0.write.lock().await;
        let state = self.state();
        if let Some(problem) = &state.file_problem {
            // Writing now would replace the owner's file with what was understood of it.
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("{problem}; fix or remove the file {RULES_FILE} by hand first"),
            ));
        }
        let (owner, ids) = make(&state.owner, self)?;
        let text = owner
            .to_toml()
            .map_err(|err| RpcError::internal(err.to_string()))?;
        if let Some(path) = self.0.path.clone() {
            tokio::task::spawn_blocking(move || write_replacing(&path, &text))
                .await
                .map_err(|err| RpcError::internal(err.to_string()))?
                .map_err(|err| {
                    tracing::error!(error = %err.kind(), "rules: the rule file could not be written");
                    RpcError::internal(format!("the rule file could not be written: {}", err.kind()))
                })?;
        }
        let policy = Arc::new(owner.policy(&self.0.builtin));
        *self.0.state.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(Loaded {
            revision: uuid::Uuid::new_v4(),
            owner,
            policy,
            file_problem: None,
        });
        tracing::info!(rules = ids.len(), "rules: the owner's tool rules changed");
        (self.0.publish)(Event::RulesChanged { ids: ids.clone() });
        Ok(ids)
    }
}

fn read_loaded(
    text: Result<Option<String>, String>,
    builtin: &PolicySet,
    commands: Option<&RuleSet>,
    mcp: Option<&McpRuleSet>,
) -> Loaded {
    let failed = |problem: String| Loaded {
        revision: uuid::Uuid::new_v4(),
        owner: OwnerRules::empty(),
        policy: Arc::new(builtin.clone()),
        file_problem: Some(problem),
    };
    let text = match text {
        Ok(Some(text)) => text,
        Ok(None) => {
            return Loaded {
                revision: uuid::Uuid::new_v4(),
                owner: OwnerRules::empty(),
                policy: Arc::new(builtin.clone()),
                file_problem: None,
            };
        }
        Err(problem) => return failed(problem),
    };
    let (Some(commands), Some(mcp)) = (commands, mcp) else {
        return failed(
            "the outbox's classifier rules did not load, so no tool rule could be checked"
                .to_owned(),
        );
    };
    match OwnerRules::parse(&text, builtin, commands, mcp) {
        Ok(owner) => Loaded {
            revision: uuid::Uuid::new_v4(),
            policy: Arc::new(owner.policy(builtin)),
            owner,
            file_problem: None,
        },
        Err(err) => failed(err.to_string()),
    }
}

/// Writes `text` beside `path` and moves it over `path`.
fn write_replacing(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("toml.new");
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, path)
}

/// A scope as the owner reads it.
pub(crate) fn scope_text(scope: &Scope) -> String {
    match scope {
        Scope::All => "all".to_owned(),
        Scope::Agent(agent) => format!("agent:{agent}"),
        Scope::Project(project) => format!("project:{project}"),
        Scope::Session(session) => format!("session:{session}"),
    }
}

fn info_of(rule: &PolicyRule, text: String, problem: Option<String>) -> RuleInfo {
    RuleInfo {
        id: Some(rule.id.clone()),
        action: Some(rule.action.name().to_owned()),
        origin: match rule.source {
            Source::Builtin => RuleOrigin::Builtin,
            Source::Owner => RuleOrigin::Owner,
            Source::Remembered => RuleOrigin::Remembered,
        },
        scope: Some(scope_text(&rule.scope)),
        text,
        problem,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    const DENY: &str = "version = 1\n[[rule]]\nid = 'no-force'\naction = 'deny'\ntool = 'Bash'\ncommand = 'git push --force'\nmatch = ['git push --force origin main']\n";
    const BROKEN: &str = "[[rule]]\nid = 'odd'\naction = 'allow'\ntool = 'Bash'\ncommand = 'git status'\nmatch = ['git log']\n";

    fn recorder() -> (Publish, Arc<Mutex<Vec<Event>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        (
            Arc::new(move |event| sink.lock().unwrap().push(event)),
            seen,
        )
    }

    fn owner_ids(rules: &ToolRules) -> Vec<Option<String>> {
        rules
            .list()
            .rules
            .into_iter()
            .filter(|r| r.origin != RuleOrigin::Builtin)
            .map(|r| r.id)
            .collect()
    }

    #[tokio::test]
    async fn saved_rules_should_survive_a_restart_and_be_announced() {
        let dir = tempfile::tempdir().unwrap();
        let (publish, seen) = recorder();
        let rules = ToolRules::load(dir.path(), publish);

        let ids = rules.save(DENY).await.unwrap();

        assert_eq!(ids, ["no-force"]);
        assert!(
            matches!(&seen.lock().unwrap()[..], [Event::RulesChanged { ids }] if ids == &["no-force"])
        );
        let again = ToolRules::load(dir.path(), Arc::new(|_| {}));
        assert_eq!(owner_ids(&again), [Some("no-force".to_owned())]);
        assert!(again.policy().rules().iter().any(|r| r.id == "no-force"));
        again.delete("no-force").await.unwrap();
        assert!(owner_ids(&ToolRules::load(dir.path(), Arc::new(|_| {}))).is_empty());
    }

    #[tokio::test]
    async fn a_broken_rule_should_be_listed_but_not_act() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(RULES_FILE), format!("{DENY}{BROKEN}")).unwrap();

        let rules = ToolRules::load(dir.path(), Arc::new(|_| {}));

        let list = rules.list();
        let odd = list
            .rules
            .iter()
            .find(|r| r.id.as_deref() == Some("odd"))
            .unwrap();
        assert!(
            odd.problem
                .as_deref()
                .unwrap_or_default()
                .contains("example")
        );
        assert!(odd.action.is_none());
        assert!(
            odd.text.contains("git status"),
            "the text is kept for fixing"
        );
        assert!(!rules.policy().rules().iter().any(|r| r.id == "odd"));
        assert!(rules.policy().rules().iter().any(|r| r.id == "no-force"));
        // A save keeps the broken rule as written.
        rules
            .save(&DENY.replace("no-force", "other"))
            .await
            .unwrap();
        let text = std::fs::read_to_string(dir.path().join(RULES_FILE)).unwrap();
        assert!(text.contains("odd"), "{text}");
    }

    #[tokio::test]
    async fn an_unreadable_file_should_act_as_no_rules_and_never_be_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RULES_FILE);
        std::fs::write(&path, "version = 1\n[[rule]\nid = 'x'").unwrap();

        let rules = ToolRules::load(dir.path(), Arc::new(|_| {}));
        let saved = rules.save(DENY).await;
        let deleted = rules.delete("x").await;

        assert!(rules.list().file_problem.is_some());
        assert_eq!(
            rules.policy().rules().len(),
            PolicySet::builtin().unwrap().rules().len()
        );
        assert_eq!(saved.unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(deleted.unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "version = 1\n[[rule]\nid = 'x'"
        );
    }

    #[tokio::test]
    async fn a_text_that_fails_should_change_nothing_and_built_in_rules_stay() {
        let dir = tempfile::tempdir().unwrap();
        let (publish, seen) = recorder();
        let rules = ToolRules::load(dir.path(), publish);

        let failed = rules.save(&format!("{DENY}{BROKEN}")).await;
        let builtin = rules.delete("outward-ask").await;

        assert_eq!(failed.unwrap_err().code, ErrorCode::BadRequest);
        assert_eq!(builtin.unwrap_err().code, ErrorCode::BadRequest);
        assert!(owner_ids(&rules).is_empty());
        assert!(seen.lock().unwrap().is_empty());
        assert!(!dir.path().join(RULES_FILE).exists());
    }
}

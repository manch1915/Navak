//! `navak providers`: the model providers the engine knows, for checking `providers.*`
//! by hand. A key is read from a hidden prompt or from stdin, never from the command
//! line, and is never printed.

use std::io::{BufRead as _, IsTerminal as _, Read as _, Write as _};
use std::process::ExitCode;

use anyhow::{Context as _, bail};
use navak_core::model::AgentKind;
use navak_core::provider::{
    AuthHeader, CheckOutcome, Compat, ProviderId, ProviderKind, ProviderOptions, ProviderState,
    ProviderStatus,
};
use navak_ipc::{
    Client, ClientError, ProviderInfo, ProviderList, ProviderTarget, SaveProvider, SecretValue,
};

use crate::args::{ProviderCompat, ProviderFields, ProvidersAction};
use crate::commands::print_json;
use crate::format::table;

/// Selects the configured provider for a built-in runtime in `navak new`.
pub(crate) fn select_account(
    requested: Option<AgentKind>,
    listed: Result<ProviderList, ClientError>,
) -> anyhow::Result<(AgentKind, Option<ProviderId>)> {
    let list = match listed {
        Ok(list) => list,
        // Before protocol 1.33 the engine had only the agent's own sign-in.
        Err(ClientError::UnsupportedVersion { .. }) => {
            return Ok((requested.unwrap_or(AgentKind::Claude), None));
        }
        Err(err) => return Err(err.into()),
    };
    let primary = list
        .providers
        .iter()
        .find(|p| p.id == list.default)
        .with_context(|| format!("the default provider {} is missing", list.default))?;
    let agent = requested.unwrap_or(primary.runtime);
    let account = if primary.runtime == agent {
        primary
    } else {
        list.providers
            .iter()
            .find(|p| p.id.builtin_agent() == Some(agent) && p.runtime == agent)
            .with_context(|| format!("the built-in provider for {} is missing", agent.as_str()))?
    };
    let provider = match account.kind {
        ProviderKind::Builtin if account.id.builtin_agent() == Some(agent) => None,
        ProviderKind::Custom if account.id.is_custom() && agent.is_builtin() => {
            Some(account.id.clone())
        }
        _ => bail!(
            "provider {} cannot run {} sessions",
            account.id,
            agent.as_str()
        ),
    };
    // With a built-in default, creating a draft on the chosen agent has always
    // worked before login. When choosing or leaving a custom account, check the
    // destination before creating anything there.
    if list.default.is_custom() && account.state.status != ProviderStatus::Connected {
        bail!(
            "provider {} is {}. Check `navak providers list`.",
            account.id,
            state_text(&account.state)
        );
    }
    Ok((agent, provider))
}

/// `navak providers <action>`.
pub(crate) async fn providers(
    client: &Client,
    action: ProvidersAction,
) -> anyhow::Result<ExitCode> {
    match action {
        ProvidersAction::List { json } => {
            let list = client.providers_list().await?;
            if json {
                print_json(&list)?;
            } else {
                print!("{}", list_text(&list));
            }
        }
        ProvidersAction::Add(fields) => {
            let Some(name) = fields.name.clone() else {
                bail!("give the provider's name with --name");
            };
            let (Some(url), Some(model)) = (fields.url.clone(), fields.model.clone()) else {
                bail!("give the API address with --url and the main model with --model");
            };
            let key = if fields.with_key {
                Some(read_key(&name)?)
            } else {
                None
            };
            let save = SaveProvider {
                id: None,
                expected_revision: None,
                name,
                compat: fields.compat.map_or(Compat::Anthropic, compat),
                base_url: url,
                auth: if fields.x_api_key {
                    AuthHeader::XApiKey
                } else {
                    AuthHeader::Bearer
                },
                models: Vec::new(),
                main_model: model,
                fast_model: fields.fast_model.clone(),
                subagent_model: fields.subagent_model.clone(),
                models_url: fields.models_url.clone(),
                options: options(&fields, ProviderOptions::default()),
                reviewer: fields.reviewer.unwrap_or(false),
                key,
            };
            let saved = client.providers_save(save).await?;
            println!(
                "added {} ({})",
                saved.provider.id,
                state_text(&saved.provider.state)
            );
            warn_key_exposure(&mut std::io::stderr());
        }
        ProvidersAction::Edit { id, fields } => {
            let id = provider_id(&id)?;
            let info = find(&client.providers_list().await?, &id)?;
            let Some(spec) = info.spec.clone() else {
                bail!("{id} is a built-in provider; it has nothing to edit");
            };
            let key = if fields.with_key {
                Some(read_key(&spec.name)?)
            } else {
                None
            };
            let save = SaveProvider {
                id: Some(id.clone()),
                expected_revision: Some(spec.revision),
                name: fields.name.clone().unwrap_or(spec.name.clone()),
                compat: fields.compat.map_or(spec.compat, compat),
                base_url: fields.url.clone().unwrap_or(spec.base_url.clone()),
                auth: if fields.x_api_key {
                    AuthHeader::XApiKey
                } else {
                    spec.auth
                },
                models: spec.models.clone(),
                main_model: fields.model.clone().unwrap_or(spec.main_model.clone()),
                fast_model: fields.fast_model.clone().or(spec.fast_model.clone()),
                subagent_model: fields
                    .subagent_model
                    .clone()
                    .or(spec.subagent_model.clone()),
                models_url: fields.models_url.clone().or(spec.models_url.clone()),
                options: options(&fields, spec.options),
                reviewer: fields.reviewer.unwrap_or(spec.reviewer),
                key,
            };
            let saved = client.providers_save(save).await?;
            println!(
                "saved {} ({}); live sessions keep the old settings until they sleep: {}",
                saved.provider.id,
                state_text(&saved.provider.state),
                saved.live_sessions
            );
            warn_key_exposure(&mut std::io::stderr());
        }
        ProvidersAction::Key { id, clear } => {
            let id = provider_id(&id)?;
            if clear {
                client.providers_clear_key(id.clone()).await?;
                println!("the key of {id} is deleted");
            } else {
                let key = read_key(id.as_str())?;
                client.providers_set_key(id.clone(), key).await?;
                println!("the key of {id} is stored for its address");
                warn_key_exposure(&mut std::io::stderr());
            }
        }
        ProvidersAction::Rm { id, yes } => {
            let id = provider_id(&id)?;
            let deletion = client.providers_delete(id.clone(), yes).await?;
            if deletion.deleted {
                println!("{id} is deleted");
            } else {
                println!(
                    "{id} is named by {} sessions and {} scheduled tasks; they will not start until moved. Run again with --yes to delete it",
                    deletion.sessions, deletion.tasks
                );
            }
        }
        ProvidersAction::Test { id, json } => {
            let id = provider_id(&id)?;
            let check = client
                .providers_test(ProviderTarget {
                    id: Some(id.clone()),
                    draft: None,
                })
                .await?;
            if json {
                print_json(&check)?;
            } else {
                let status = check
                    .http_status
                    .map(|code| format!(" (HTTP {code})"))
                    .unwrap_or_default();
                let took = check
                    .latency_ms
                    .map(|ms| format!(" in {ms} ms"))
                    .unwrap_or_default();
                println!("{id}: {}{status}{took}", outcome_text(check.outcome));
            }
            if check.outcome != CheckOutcome::Ok {
                return Ok(ExitCode::FAILURE);
            }
        }
        ProvidersAction::Models { id, json } => {
            let id = provider_id(&id)?;
            let models = client
                .providers_models(ProviderTarget {
                    id: Some(id),
                    draft: None,
                })
                .await?;
            if json {
                print_json(&models)?;
            } else {
                for model in &models.models {
                    match &model.display_name {
                        Some(name) => println!("{}  {name}", model.id),
                        None => println!("{}", model.id),
                    }
                }
            }
        }
        ProvidersAction::Default { id } => {
            let id = provider_id(&id)?;
            client.providers_set_default(id.clone()).await?;
            println!("new sessions get {id}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Printed after a custom provider is saved. The CLI gets the key in its environment and
/// runs `git` in the project folder, so a repository with prepared git settings (filters,
/// `core.fsmonitor`, a signing program) can start a program that reads the key.
const KEY_EXPOSURE_WARNING: &str = "warning: the provider's key is visible to programs the project starts \
(for example through its git settings); use your own provider only in projects you trust";

fn warn_key_exposure(out: &mut impl std::io::Write) {
    // A warning that fails to print must not turn a saved provider into an error.
    let _ = writeln!(out, "{KEY_EXPOSURE_WARNING}");
}

fn provider_id(text: &str) -> anyhow::Result<ProviderId> {
    ProviderId::parse(text.trim()).with_context(|| format!("{text:?} is not a provider id"))
}

fn find(list: &ProviderList, id: &ProviderId) -> anyhow::Result<ProviderInfo> {
    list.providers
        .iter()
        .find(|p| &p.id == id)
        .cloned()
        .with_context(|| format!("no provider {id}"))
}

fn compat(compat: ProviderCompat) -> Compat {
    match compat {
        ProviderCompat::Anthropic => Compat::Anthropic,
        ProviderCompat::OpenaiResponses => Compat::OpenAiResponses,
    }
}

fn options(fields: &ProviderFields, base: ProviderOptions) -> ProviderOptions {
    ProviderOptions {
        simple_system_prompt: fields.simple_prompt.unwrap_or(base.simple_system_prompt),
        disable_experimental_betas: fields.no_betas.unwrap_or(base.disable_experimental_betas),
        allow_insecure_http: fields.insecure_http.unwrap_or(base.allow_insecure_http),
    }
}

/// The key from a hidden prompt when stdin is a console, otherwise all of stdin without
/// the final line break. Never from the command line, where every process could read it.
fn read_key(name: &str) -> anyhow::Result<SecretValue> {
    let stdin = std::io::stdin();
    let mut value = String::new();
    if stdin.is_terminal() {
        eprint!("API key of {name} (not shown): ");
        let _ = std::io::stderr().flush();
        let echo = navak_win::console::echo_off().context("hiding the input")?;
        stdin
            .lock()
            .read_line(&mut value)
            .context("reading the key")?;
        drop(echo);
        eprintln!();
    } else {
        stdin
            .lock()
            .read_to_string(&mut value)
            .context("reading the key from stdin")?;
    }
    let trimmed = value.trim_end_matches(['\r', '\n']).len();
    value.truncate(trimmed);
    if value.is_empty() {
        bail!("the key is empty; nothing stored");
    }
    Ok(SecretValue::new(value))
}

fn state_text(state: &ProviderState) -> String {
    let status = match state.status {
        ProviderStatus::Connected => "connected",
        ProviderStatus::NotInstalled => "not installed",
        ProviderStatus::SignedOut => "signed out",
        ProviderStatus::LimitReached => "limit reached",
        ProviderStatus::Unavailable => "unavailable",
        ProviderStatus::Unknown => "unknown",
    };
    match state.problem {
        Some(problem) => format!(
            "{status}: {}",
            serde_json::to_value(problem)
                .ok()
                .and_then(|v| v.as_str().map(|s| s.replace('_', " ")))
                .unwrap_or_default()
        ),
        None => status.to_owned(),
    }
}

fn outcome_text(outcome: CheckOutcome) -> &'static str {
    match outcome {
        CheckOutcome::Ok => "ok",
        CheckOutcome::Unreachable => "the address did not answer",
        CheckOutcome::Tls => "the secure connection failed",
        CheckOutcome::BadKey => "the key was not taken",
        CheckOutcome::InsufficientFunds => "no money left on the account",
        CheckOutcome::ModelNotFound => "the model is not there",
        CheckOutcome::RateLimited => "too many requests",
        CheckOutcome::ServerError => "the server failed",
        CheckOutcome::NotAnApi => "the address is not an API of its kind",
        CheckOutcome::Other => "another failure",
    }
}

fn list_text(list: &ProviderList) -> String {
    let rows: Vec<[String; 6]> = list
        .providers
        .iter()
        .map(|p| {
            let kind = match p.compat {
                None => "subscription".to_owned(),
                Some(Compat::Anthropic) => "API · Anthropic".to_owned(),
                Some(Compat::OpenAiResponses) => "API · OpenAI Responses".to_owned(),
            };
            let key = match (p.compat, p.has_key) {
                (None, _) => String::new(),
                (Some(_), true) => "key stored".to_owned(),
                (Some(_), false) => "no key".to_owned(),
            };
            let default = if p.id == list.default { "*" } else { "" };
            [
                format!("{}{default}", p.id),
                p.name.clone(),
                kind,
                state_text(&p.state),
                p.default_model.clone().unwrap_or_default(),
                key,
            ]
        })
        .collect();
    table(["ID", "NAME", "KIND", "STATE", "MODEL", "KEY"], &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_should_read_in_words() {
        let state = ProviderState::with_problem(
            ProviderStatus::SignedOut,
            navak_core::provider::ProviderProblem::KeyAddressMismatch,
        );

        assert_eq!(state_text(&state), "signed out: key address mismatch");
        assert_eq!(state_text(&ProviderState::connected()), "connected");
    }

    #[test]
    fn the_key_warning_should_name_the_risk_and_the_rule() {
        let mut out = Vec::new();

        warn_key_exposure(&mut out);

        let text = String::from_utf8(out).unwrap_or_default();
        assert!(text.starts_with("warning: "), "{text}");
        assert!(text.contains("git settings"), "{text}");
        assert!(text.contains("projects you trust"), "{text}");
        assert!(text.ends_with('\n'), "{text}");
    }
}

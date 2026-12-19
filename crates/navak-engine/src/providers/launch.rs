//! Planning a process of a session on a custom provider.
//!
//! Every process gets a plan made right before it starts, in the session's own task
//! (never in a request handler): one row of the database, the key read from the
//! credential store for the origin of the address stored now (a key entered for another
//! origin is never handed out), the `claude` executable's version checked (the one the
//! session starts, and at least [`MIN_CLI_VERSION`]), and the launch of
//! `navak_agents::claude::provider_env` built from them. When any step fails, the
//! session fails with words a client reads as a [`FailureCode`]; nothing falls back to
//! the user's own sign-in.
//!
//! The version is asked of the executable at every start, not remembered: the locator
//! may give a `claude.cmd` of npm, which stays the same file while the package behind it
//! changes, so nothing about the file tells an update from a downgrade. One `--version`
//! per start costs well under the start of the CLI itself, and runs in the session's own
//! task, holding up no other session.
//!
//! Right before the process starts, the plan is confirmed ([`Providers::confirm_plan`])
//! under the read side of the providers' launch lock: the provider is still stored at the
//! revision the plan read, and its key is still the one the plan carries. Changing or
//! deleting a provider takes the write side, so it waits for a start in that window and
//! then sees the started process as live.
//!
//! [`MIN_CLI_VERSION`]: navak_agents::claude::provider_env::MIN_CLI_VERSION
//! [`FailureCode`]: navak_core::model::FailureCode

use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;

use navak_agents::claude::provider_env::{
    self, ApiKey, CheckedCli, CustomEndpoint, EndpointError, MIN_CLI_VERSION,
};
use navak_core::model::{
    PROVIDER_ADDRESS_CHANGED_WORDS, PROVIDER_CLI_TOO_OLD_WORDS, PROVIDER_KEY_MISSING_WORDS,
    PROVIDER_REMOVED_WORDS, Session,
};
use navak_core::provider::{AuthHeader, Compat, ProviderId, ProviderSpec};
use navak_providers::{BoundKey, Endpoint, KeyError, Origin, Secret};
use navak_sessions::{BoxFuture, PlanBasis, ProcessHold, ProviderPlan, ProviderPlanner};

use super::{Providers, ops};

/// What a plan was made from: the provider's id and revision, the origin its key was
/// read for, and the key. Compared with what is stored right before the process starts.
struct Basis {
    provider: ProviderId,
    revision: u64,
    origin: Origin,
    key: Secret,
}

/// The exact endpoint, options, models and credential confirmed by the owner.
/// Estimates keep a digest instead of the key or the process environment.
#[derive(Clone)]
pub(crate) struct ReviewBinding {
    spec: Arc<ProviderSpec>,
    key_digest: [u8; 32],
}

pub(crate) enum ReviewLaunch {
    Cli(Option<ProviderPlan>),
    Responses(Box<navak_providers::net::ResponsesReview>),
}

impl std::fmt::Debug for ReviewBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewBinding")
            .field("provider", &self.spec.id)
            .finish_non_exhaustive()
    }
}

/// What a session reads when its provider changed between its plan and its start.
const CHANGED_WHILE_STARTING: &str =
    "the session's provider was changed while the session was starting; send the message again";

/// Asks `exe` for its version, every time: see the module's documentation.
async fn check_cli(exe: &Path) -> Result<CheckedCli, String> {
    CheckedCli::probe(exe).await.map_err(|err| match err {
        EndpointError::CliTooOld { found } => too_old(&found),
        other => format!("Navak did not start the session: {other}"),
    })
}

/// What a session reads when its provider cannot run it.
fn failed(provider: &ProviderId, words: &str, what_now: &str) -> String {
    format!("Navak did not start the session: {words} (`{provider}`). {what_now}")
}

/// The words of a launch refused by the CLI's version.
fn too_old(found: &str) -> String {
    let (major, minor, patch) = MIN_CLI_VERSION;
    format!(
        "Claude Code {found} {PROVIDER_CLI_TOO_OLD_WORDS}: it would pass the provider's key to the commands it runs. Update Claude Code to {major}.{minor}.{patch} or later."
    )
}

impl Providers {
    pub(crate) async fn bind_review(&self, spec: &ProviderSpec) -> Result<ReviewBinding, String> {
        let _guard = self.0.launches.read().await;
        let (key, _) = self.review_key(spec).await?;
        Ok(ReviewBinding {
            spec: Arc::new(spec.clone()),
            key_digest: Sha256::digest(key.secret().expose()).into(),
        })
    }

    async fn review_key(&self, expected: &ProviderSpec) -> Result<(BoundKey, Endpoint), String> {
        let spec = self.spec(&expected.id).await.map_err(|e| e.message)?;
        if &spec != expected
            || self.custom_info(spec).await.state.status
                != navak_core::provider::ProviderStatus::Connected
        {
            return Err(format!(
                "review provider `{}` changed or is unavailable; request a new estimate",
                expected.id
            ));
        }
        let endpoint = ops::endpoint_of(expected)
            .map_err(|_| "the review provider's address is unavailable")?;
        let key = self.launch_key(&expected.id, endpoint.origin()).await?;
        Ok((key, endpoint))
    }

    /// Checks both chosen accounts under a single lock; the caller holds it
    /// through prompt submission. Only the account running this turn gets a plan.
    pub(crate) async fn review_launch(
        &self,
        pair: [Option<&ReviewBinding>; 2],
        chosen: Option<(&ProviderId, &str)>,
    ) -> Result<(ReviewLaunch, Option<ProcessHold>), String> {
        if pair.iter().all(Option::is_none) && chosen.is_none() {
            return Ok((ReviewLaunch::Cli(None), None));
        }
        let hold = Arc::clone(&self.0.launches).read_owned().await;
        let mut launch = None;
        for binding in pair.into_iter().flatten() {
            let (key, endpoint) = self.review_key(&binding.spec).await?;
            let digest: [u8; 32] = Sha256::digest(key.secret().expose()).into();
            if digest != binding.key_digest {
                return Err(format!(
                    "review provider `{}` changed its credential; request a new estimate",
                    binding.spec.id
                ));
            }
            if let Some((id, model)) = chosen
                && id == &binding.spec.id
                && launch.is_none()
            {
                if !ops::offers(&binding.spec, model) {
                    return Err("the review model is unavailable".to_owned());
                }
                launch = Some(match binding.spec.compat {
                    Compat::Anthropic => ReviewLaunch::Cli(Some(
                        self.claude_launch(&binding.spec, &endpoint, &key, model.to_owned())
                            .await?,
                    )),
                    Compat::OpenAiResponses => {
                        let net = self.net().map_err(|e| e.message)?;
                        let request = net
                            .prepare_review(&endpoint, &key, model)
                            .map_err(|err| err.to_string())?;
                        ReviewLaunch::Responses(Box::new(request))
                    }
                });
            }
        }
        if chosen.is_some() && launch.is_none() {
            return Err("no confirmed account for this review".to_owned());
        }
        Ok((
            launch.unwrap_or(ReviewLaunch::Cli(None)),
            Some(ProcessHold::new(hold)),
        ))
    }
    /// The stored key of `id` for `origin`, as the words a session fails with.
    async fn launch_key(
        &self,
        id: &ProviderId,
        origin: &Origin,
    ) -> Result<navak_providers::BoundKey, String> {
        let keys = self.0.keys.clone();
        let origin = origin.clone();
        let target = id.clone();
        let key = tokio::task::spawn_blocking(move || keys.get(target.as_str(), &origin))
            .await
            .map_err(|err| err.to_string())?;
        match key {
            Ok(Some(key)) => Ok(key),
            Ok(None) => Err(failed(
                id,
                PROVIDER_KEY_MISSING_WORDS,
                "Enter the provider's key.",
            )),
            Err(KeyError::AddressMismatch) => Err(failed(
                id,
                PROVIDER_ADDRESS_CHANGED_WORDS,
                "Enter the key again for the provider's address.",
            )),
            Err(err) => Err(failed(
                id,
                "the key of the session's provider could not be read",
                &err.to_string(),
            )),
        }
    }

    /// Whether `plan` still holds right before its process starts; the hold keeps every
    /// change of a provider waiting until the process counts as live.
    pub(crate) async fn confirm_plan(&self, plan: &ProviderPlan) -> Result<ProcessHold, String> {
        let Some(basis) = plan.basis().get::<Basis>() else {
            return Err("Navak did not start the session: its plan was not made here".to_owned());
        };
        let starting = Arc::clone(&self.0.launches).read_owned().await;
        let wanted = basis.provider.clone();
        let spec: Option<ProviderSpec> = self
            .0
            .store
            .call(move |db| db.provider(&wanted))
            .await
            .map_err(|err| format!("Navak could not read the session's provider: {err}"))?;
        let Some(spec) = spec else {
            return Err(failed(
                &basis.provider,
                PROVIDER_REMOVED_WORDS,
                "Move the session to another provider or hand it over.",
            ));
        };
        if spec.revision != basis.revision {
            return Err(format!(
                "Navak did not start the session: {CHANGED_WHILE_STARTING} (`{}`).",
                basis.provider
            ));
        }
        let key = self.launch_key(&basis.provider, &basis.origin).await?;
        if key.secret().expose() != basis.key.expose() {
            return Err(format!(
                "Navak did not start the session: {CHANGED_WHILE_STARTING} (`{}`).",
                basis.provider
            ));
        }
        Ok(ProcessHold::new(starting))
    }

    async fn plan_session(&self, session: Session) -> Result<ProviderPlan, String> {
        let Some(id) = session.provider.clone() else {
            return Err("the session has no custom provider".to_owned());
        };
        let wanted = id.clone();
        let spec: Option<ProviderSpec> = self
            .0
            .store
            .call(move |db| db.provider(&wanted))
            .await
            .map_err(|err| format!("Navak could not read the session's provider: {err}"))?;
        let Some(spec) = spec else {
            return Err(failed(
                &id,
                PROVIDER_REMOVED_WORDS,
                "Move the session to another provider or hand it over.",
            ));
        };
        if spec.runtime() != session.agent {
            return Err(failed(
                &id,
                "this engine cannot run the session on its provider",
                "Move the session to another provider.",
            ));
        }
        let endpoint = ops::endpoint_of(&spec).map_err(|err| {
            failed(
                &id,
                "the address of the session's provider cannot be used",
                &format!("Change it in the provider's settings ({err})."),
            )
        })?;
        let key = self.launch_key(&id, endpoint.origin()).await?;
        let model = match session.model.as_deref() {
            Some(model) if spec.offers(model) => model.to_owned(),
            Some(_) if spec.compat == Compat::OpenAiResponses => {
                return Err(failed(
                    &id,
                    "the selected model is no longer available",
                    "Choose a model offered by this provider.",
                ));
            }
            _ => spec.main_model.clone(),
        };
        match spec.compat {
            Compat::Anthropic => self.claude_launch(&spec, &endpoint, &key, model).await,
            Compat::OpenAiResponses => self.plan_responses(&session, &spec, endpoint, key, model),
        }
    }

    async fn claude_launch(
        &self,
        spec: &ProviderSpec,
        endpoint: &Endpoint,
        key: &BoundKey,
        model: String,
    ) -> Result<ProviderPlan, String> {
        let id = &spec.id;
        let exe = self.0.cli.executable().map_err(|err| err.to_string())?;
        let cli = check_cli(&exe).await?;
        let context_window = spec
            .models
            .iter()
            .find(|offered| offered.id == model)
            .and_then(|offered| offered.context_window);
        let Some(secret) = key.secret().expose_str() else {
            return Err(failed(
                id,
                "the key of the session's provider could not be read",
                "Enter it again.",
            ));
        };
        let custom = CustomEndpoint {
            base_url: endpoint.base_url().as_str().to_owned(),
            auth: match spec.auth {
                AuthHeader::Bearer => provider_env::AuthHeader::Bearer,
                AuthHeader::XApiKey => provider_env::AuthHeader::XApiKey,
            },
            key: ApiKey::new(secret),
            main_model: model,
            fast_model: spec.fast_model.clone(),
            subagent_model: spec.subagent_model.clone(),
            context_window,
            simple_system_prompt: spec.options.simple_system_prompt,
            disable_experimental_betas: spec.options.disable_experimental_betas,
        };
        let launch = provider_env::launch(&custom, std::env::vars_os(), &cli)
            .map_err(|err| format!("Navak did not start the session: {err}"))?;
        tracing::debug!(provider = %id, cli = cli.version(), "a process starts on a custom provider");
        let basis = plan_basis(spec, endpoint, key);
        Ok(ProviderPlan::Claude(Arc::new(launch), basis))
    }

    fn plan_responses(
        &self,
        session: &Session,
        spec: &ProviderSpec,
        endpoint: navak_providers::Endpoint,
        key: navak_providers::BoundKey,
        model: String,
    ) -> Result<ProviderPlan, String> {
        use navak_agents::codex::provider::{ResponsesEndpoint, launch};
        use navak_providers::{LeaseRequest, Relay};

        self.0
            .codex_cli
            .executable()
            .map_err(|err| err.to_string())?;
        let relay = self
            .0
            .relay
            .get_or_init(|| Relay::new(Default::default()))
            .as_ref()
            .map_err(ToString::to_string)?;
        let basis = plan_basis(spec, &endpoint, &key);
        let grant = relay
            .lease(LeaseRequest {
                session: session.id.to_string(),
                endpoint,
                key,
            })
            .map_err(|err| err.to_string())?;
        let token = grant
            .token
            .expose_str()
            .ok_or("the local relay could not create a session token")?;
        let mask = self
            .0
            .masking
            .known()
            .scope(token)
            .ok_or("the local relay credential could not be masked")?;
        let options = ResponsesEndpoint {
            id: spec.id.to_string(),
            name: spec.name.clone(),
            base_url: format!("{}/v1", grant.base_url),
            key: ApiKey::new(token),
            model,
            codex_home: self.0.paths.responses_home(&session.id),
        };
        // The CLI only contacts loopback. The relay owns the upstream TLS and proxy settings.
        let cli = launch(&options, std::iter::empty::<(String, String)>())
            .map_err(|err| format!("Navak did not start the session: {err}"))?;
        Ok(
            ProviderPlan::Codex(Arc::new(cli), basis)
                .holding(ProcessHold::new((grant.lease, mask))),
        )
    }
}

fn plan_basis(spec: &ProviderSpec, endpoint: &Endpoint, key: &BoundKey) -> PlanBasis {
    PlanBasis::new(Basis {
        provider: spec.id.clone(),
        revision: spec.revision,
        origin: endpoint.origin().clone(),
        key: Secret::new(key.secret().expose().to_vec()),
    })
}

impl ProviderPlanner for Providers {
    fn plan(&self, session: &Session) -> BoxFuture<'static, Result<ProviderPlan, String>> {
        let this = self.clone();
        let session = session.clone();
        Box::pin(async move { this.plan_session(session).await })
    }

    fn confirm(
        &self,
        _session: &Session,
        plan: &ProviderPlan,
    ) -> BoxFuture<'static, Result<ProcessHold, String>> {
        let this = self.clone();
        let plan = plan.clone();
        Box::pin(async move { this.confirm_plan(&plan).await })
    }
}

#[cfg(test)]
mod tests {
    use navak_core::model::FailureCode;

    use super::*;

    #[test]
    fn every_refusal_should_carry_the_words_of_its_failure_code() {
        let id = ProviderId::parse("p-x").unwrap();
        let cases = [
            (
                failed(&id, PROVIDER_REMOVED_WORDS, "."),
                FailureCode::ProviderRemoved,
            ),
            (
                failed(&id, PROVIDER_KEY_MISSING_WORDS, "."),
                FailureCode::ProviderKeyMissing,
            ),
            (
                failed(&id, PROVIDER_ADDRESS_CHANGED_WORDS, "."),
                FailureCode::ProviderAddressChanged,
            ),
            (too_old("2.1.100"), FailureCode::ProviderCliTooOld),
        ];

        for (text, code) in cases {
            assert_eq!(
                FailureCode::of_last_error(Some(&text)),
                Some(code),
                "{text}"
            );
        }
        assert!(too_old("2.1.100").contains("2.1.251"));
    }

    /// A `claude.cmd` like npm's, answering `--version` with what `version.txt` beside it
    /// says: the same file, whatever version is installed behind it.
    #[tokio::test]
    async fn the_version_should_be_asked_at_every_start_of_the_same_cmd_file() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = dir.path().join("claude.cmd");
        std::fs::write(&cmd, "@echo off\r\ntype \"%~dp0version.txt\"\r\n").unwrap();
        let version = dir.path().join("version.txt");
        std::fs::write(&version, "2.1.302 (Claude Code)\r\n").unwrap();
        let stamp = |path: &Path| {
            let meta = std::fs::metadata(path).unwrap();
            (meta.len(), meta.modified().unwrap())
        };
        let before = stamp(&cmd);

        let first = check_cli(&cmd).await;
        std::fs::write(&version, "2.1.200 (Claude Code)\r\n").unwrap();
        let second = check_cli(&cmd).await;

        assert_eq!(stamp(&cmd), before, "the .cmd file itself did not change");
        assert_eq!(
            first.map(|cli| cli.version().to_owned()),
            Ok("2.1.302".to_owned())
        );
        let refused = second.map(|cli| cli.version().to_owned()).unwrap_err();
        assert_eq!(
            FailureCode::of_last_error(Some(&refused)),
            Some(FailureCode::ProviderCliTooOld),
            "{refused}"
        );
    }
}

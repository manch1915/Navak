//! Checking what a client sends about a custom provider, and translating between the
//! protocol's words (`navak_core::provider`) and those of the network crate
//! (`navak_providers`). The two name the same things differently on purpose: the
//! network crate does not depend on the protocol. Every translation is spelled out
//! here, so a new word on either side fails to compile instead of being read as
//! another.

use navak_core::model::Timestamp;
use navak_core::provider::{
    AuthHeader, CUSTOM_PREFIX, CheckOutcome, Compat, MAX_PROVIDER_ID_LEN, ModelSource, ProviderId,
    ProviderModel, ProviderOptions, ProviderSpec,
};
use navak_ipc::{MAX_PROVIDER_MODELS, MAX_PROVIDER_NAME_CHARS, RpcError, SaveProvider};
use navak_providers::{AddressError, AddressPolicy, ApiUrl, Endpoint, valid_model_id};

/// Longest display name of a model kept, in characters.
const MAX_DISPLAY_NAME_CHARS: usize = 128;

/// Why a plain `http` address outside this computer is refused.
const INSECURE_HTTP: &str = "the address cannot be used: plain http is accepted only for this computer (localhost, 127.0.0.1); use https for an API on the local network";

/// Whether the agents' launch on a custom provider takes `url`: `https`, or `http` to
/// this computer.
pub(crate) fn launchable(url: &ApiUrl) -> bool {
    url.is_https() || url.is_loopback()
}

/// The network crate's word for a wire API.
pub(crate) fn net_compat(compat: Compat) -> navak_providers::Compat {
    match compat {
        Compat::Anthropic => navak_providers::Compat::Anthropic,
        Compat::OpenAiResponses => navak_providers::Compat::OpenAiResponses,
    }
}

/// The protocol's word for a wire API of the network crate.
#[cfg(test)]
pub(crate) fn core_compat(compat: navak_providers::Compat) -> Compat {
    match compat {
        navak_providers::Compat::Anthropic => Compat::Anthropic,
        navak_providers::Compat::OpenAiResponses => Compat::OpenAiResponses,
    }
}

/// The network crate's word for how the key is sent.
pub(crate) fn net_auth(auth: AuthHeader) -> navak_providers::AuthHeader {
    match auth {
        AuthHeader::Bearer => navak_providers::AuthHeader::Bearer,
        AuthHeader::XApiKey => navak_providers::AuthHeader::XApiKey,
    }
}

/// The protocol's word for how a check of the network crate ended.
pub(crate) fn outcome(outcome: navak_providers::CheckOutcome) -> CheckOutcome {
    use navak_providers::CheckOutcome as Net;
    match outcome {
        Net::Ok => CheckOutcome::Ok,
        Net::Unreachable => CheckOutcome::Unreachable,
        Net::Tls => CheckOutcome::Tls,
        Net::BadKey => CheckOutcome::BadKey,
        Net::InsufficientFunds => CheckOutcome::InsufficientFunds,
        Net::ModelNotFound => CheckOutcome::ModelNotFound,
        Net::RateLimited => CheckOutcome::RateLimited,
        Net::ServerError => CheckOutcome::ServerError,
        Net::NotAnApi => CheckOutcome::NotAnApi,
        Net::Other => CheckOutcome::Other,
    }
}

/// The address rules a provider's switches allow.
pub(crate) fn policy(options: &ProviderOptions) -> AddressPolicy {
    AddressPolicy {
        allow_insecure_http: options.allow_insecure_http,
    }
}

/// Where and how to reach the API of `spec`, under the address rules; never a key.
///
/// # Errors
/// The rule the stored address breaks (it was changed outside Navak, or the rules grew
/// stricter since it was saved).
pub(crate) fn endpoint_of(spec: &ProviderSpec) -> Result<Endpoint, AddressError> {
    endpoint(
        spec.compat,
        &spec.base_url,
        spec.auth,
        spec.models_url.as_deref(),
        &spec.options,
    )
}

fn endpoint(
    compat: Compat,
    base_url: &str,
    auth: AuthHeader,
    models_url: Option<&str>,
    options: &ProviderOptions,
) -> Result<Endpoint, AddressError> {
    let policy = policy(options);
    let base = ApiUrl::parse(base_url, policy)?;
    let endpoint = Endpoint::new(net_compat(compat), base).with_auth(net_auth(auth));
    match models_url {
        None => Ok(endpoint),
        Some(url) => endpoint.with_models_url(ApiUrl::parse(url, policy)?),
    }
}

/// A provider description a client sent, checked and normalized, with its endpoint.
#[derive(Debug)]
pub(crate) struct Checked {
    /// As it will be stored; `revision` and the times are set by the store.
    pub(crate) spec: ProviderSpec,
    /// Where its key may go.
    pub(crate) endpoint: Endpoint,
}

fn bad(message: impl Into<String>) -> RpcError {
    RpcError::bad_request(message)
}

fn check_text(text: &str, what: &str, max: usize) -> Result<String, RpcError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(bad(format!("{what} is empty")));
    }
    if text.chars().any(char::is_control) {
        return Err(bad(format!("{what} has a control character")));
    }
    if text.chars().count() > max {
        return Err(bad(format!("{what} is longer than {max} characters")));
    }
    Ok(text.to_owned())
}

fn check_model_id(id: &str, what: &str) -> Result<String, RpcError> {
    let id = id.trim();
    if !valid_model_id(id) {
        return Err(bad(format!(
            "{what} is not a model id: letters, digits and `._:/@+-`, not starting with `-`"
        )));
    }
    Ok(id.to_owned())
}

/// Checks `save` as the description of provider `id`: name, address (with the rules of
/// its switches), models and the model choices. When the description lists no model,
/// the chosen ones become its list.
///
/// # Errors
/// `bad_request` naming the first thing that is wrong; never quoting an address.
pub(crate) fn check_save(save: &SaveProvider, id: ProviderId) -> Result<Checked, RpcError> {
    let name = check_text(&save.name, "the name", MAX_PROVIDER_NAME_CHARS)?;
    // Responses always sends a bearer token; another choice would be dropped silently.
    let auth = match save.compat {
        Compat::Anthropic => save.auth,
        Compat::OpenAiResponses => AuthHeader::Bearer,
    };
    let endpoint = endpoint(
        save.compat,
        &save.base_url,
        auth,
        save.models_url.as_deref(),
        &save.options,
    )
    .map_err(|err| bad(format!("the address cannot be used: {err}")))?;
    // One rule over the address rules: what the launch of an agent on the provider takes.
    // The launch accepts `https`, or `http` to this computer only, whatever the switch
    // for the local network says; a provider saved with another address would only fail
    // at its first session.
    if !launchable(endpoint.base_url()) {
        return Err(bad(INSECURE_HTTP));
    }
    let models_url = match &save.models_url {
        None => None,
        Some(url) => Some(
            ApiUrl::parse(url, policy(&save.options))
                .map_err(|err| bad(format!("the model list address cannot be used: {err}")))?
                .as_str()
                .to_owned(),
        ),
    };
    if save.models.len() > MAX_PROVIDER_MODELS {
        return Err(bad(format!(
            "a provider holds at most {MAX_PROVIDER_MODELS} models"
        )));
    }
    let mut models: Vec<ProviderModel> = Vec::with_capacity(save.models.len());
    for model in &save.models {
        let id = check_model_id(&model.id, "a model's id")?;
        if models.iter().any(|kept| kept.id == id) {
            return Err(bad(format!("the model {id} is listed twice")));
        }
        let display_name = match &model.display_name {
            None => None,
            Some(text) if text.trim().is_empty() => None,
            Some(text) => Some(check_text(text, "a model's name", MAX_DISPLAY_NAME_CHARS)?),
        };
        let effort_levels = model
            .effort_levels
            .iter()
            .map(|level| check_text(level, "an effort level", 32))
            .collect::<Result<Vec<_>, _>>()?;
        models.push(ProviderModel {
            id,
            display_name,
            context_window: model.context_window,
            effort_levels,
            images: model.images,
            source: model.source,
        });
    }
    let main_model = check_model_id(&save.main_model, "the main model")?;
    let fast_model = save
        .fast_model
        .as_deref()
        .filter(|model| !model.trim().is_empty())
        .map(|model| check_model_id(model, "the fast model"))
        .transpose()?;
    let subagent_model = save
        .subagent_model
        .as_deref()
        .filter(|model| !model.trim().is_empty())
        .map(|model| check_model_id(model, "the subagent model"))
        .transpose()?;
    let chosen = [
        Some(&main_model),
        fast_model.as_ref(),
        subagent_model.as_ref(),
    ];
    if models.is_empty() {
        for model in chosen.into_iter().flatten() {
            if !models.iter().any(|kept| &kept.id == model) {
                models.push(ProviderModel {
                    id: model.clone(),
                    display_name: None,
                    context_window: None,
                    effort_levels: Vec::new(),
                    images: None,
                    source: ModelSource::Manual,
                });
            }
        }
    } else if let Some(missing) = chosen
        .into_iter()
        .flatten()
        .find(|model| !models.iter().any(|kept| &&kept.id == model))
    {
        return Err(bad(format!(
            "the model {missing} is not in the provider's list"
        )));
    }
    Ok(Checked {
        spec: ProviderSpec {
            id,
            name,
            compat: save.compat,
            base_url: endpoint.base_url().as_str().to_owned(),
            auth,
            models,
            main_model,
            fast_model,
            subagent_model,
            models_url,
            options: save.options,
            reviewer: save.reviewer,
            revision: 0,
            created_at: 0,
            updated_at: 0,
        },
        endpoint,
    })
}

/// The id a new custom provider named `name` gets: `p-` and the name's letters and
/// digits in lower case, other characters as `-`, made unique with `-2`, `-3`… against
/// `taken`. A name without a Latin letter or digit gives `p-provider`.
pub(crate) fn slug(name: &str, taken: &dyn Fn(&str) -> bool) -> Option<ProviderId> {
    let mut base = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c.to_ascii_lowercase());
        } else if !base.ends_with('-') {
            base.push('-');
        }
    }
    let base = base.trim_matches('-');
    let base = if base.is_empty() { "provider" } else { base };
    // Room for the prefix and a suffix of up to four characters.
    let room = MAX_PROVIDER_ID_LEN - CUSTOM_PREFIX.len() - 4;
    let base: String = base.chars().take(room).collect();
    let base = base.trim_end_matches('-');
    (1..1000).find_map(|n| {
        let candidate = if n == 1 {
            format!("{CUSTOM_PREFIX}{base}")
        } else {
            format!("{CUSTOM_PREFIX}{base}-{n}")
        };
        let id = ProviderId::parse(&candidate).ok()?;
        (!taken(id.as_str())).then_some(id)
    })
}

/// Whether `model` is one `spec` offers.
pub(crate) fn offers(spec: &ProviderSpec, model: &str) -> bool {
    spec.offers(model)
}

/// Now, in Unix milliseconds.
pub(crate) fn now_ms() -> Timestamp {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(value: serde_json::Value) -> SaveProvider {
        serde_json::from_value(value).unwrap()
    }

    fn draft() -> serde_json::Value {
        serde_json::json!({"name":" DeepSeek ","compat":"anthropic",
            "base_url":"https://api.deepseek.test/anthropic/","main_model":"flash"})
    }

    fn id(text: &str) -> ProviderId {
        ProviderId::parse(text).unwrap()
    }

    #[test]
    fn the_two_spellings_of_the_wire_api_should_translate_both_ways() {
        for compat in [Compat::Anthropic, Compat::OpenAiResponses] {
            assert_eq!(core_compat(net_compat(compat)), compat);
        }
        // The protocol says `openai_responses`, the network crate `open_ai_responses`.
        assert_eq!(
            serde_json::to_value(Compat::OpenAiResponses).unwrap(),
            "openai_responses"
        );
        assert_eq!(
            serde_json::to_value(net_compat(Compat::OpenAiResponses)).unwrap(),
            "open_ai_responses"
        );
        assert_eq!(
            net_auth(AuthHeader::XApiKey),
            navak_providers::AuthHeader::XApiKey
        );
    }

    #[test]
    fn every_outcome_should_keep_its_word() {
        use navak_providers::CheckOutcome as Net;
        for net in [
            Net::Ok,
            Net::Unreachable,
            Net::Tls,
            Net::BadKey,
            Net::InsufficientFunds,
            Net::ModelNotFound,
            Net::RateLimited,
            Net::ServerError,
            Net::NotAnApi,
            Net::Other,
        ] {
            assert_eq!(
                serde_json::to_value(outcome(net)).unwrap(),
                serde_json::to_value(net).unwrap()
            );
        }
    }

    #[test]
    fn a_draft_should_be_normalized_and_its_models_filled_from_the_choices() {
        let checked = check_save(&save(draft()), id("p-deepseek")).unwrap();

        assert_eq!(checked.spec.name, "DeepSeek");
        assert_eq!(checked.spec.base_url, "https://api.deepseek.test/anthropic");
        assert_eq!(
            checked.endpoint.origin().as_str(),
            "https://api.deepseek.test:443"
        );
        let ids: Vec<&str> = checked.spec.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["flash"]);
    }

    #[test]
    fn a_bad_address_name_or_model_should_be_refused_without_quoting_the_address() {
        let cases = [
            (
                "base_url",
                serde_json::json!("http://api.deepseek.test/secret-path"),
            ),
            ("base_url", serde_json::json!("ftp://api.deepseek.test")),
            ("name", serde_json::json!("  ")),
            ("main_model", serde_json::json!("-rm")),
            (
                "models_url",
                serde_json::json!("https://other.test/secret-path/models"),
            ),
        ];

        for (field, value) in cases {
            let mut draft = draft();
            draft[field] = value;
            let err = check_save(&save(draft), id("p-x")).unwrap_err();
            assert_eq!(err.code, navak_ipc::ErrorCode::BadRequest, "{field}");
            assert!(!err.message.contains("secret-path"), "{}", err.message);
        }
    }

    #[test]
    fn a_choice_outside_the_listed_models_should_be_refused() {
        let mut draft = draft();
        draft["models"] = serde_json::json!([{"id":"pro"}]);

        let err = check_save(&save(draft), id("p-x")).unwrap_err();

        assert!(err.message.contains("flash"), "{}", err.message);
    }

    #[test]
    fn local_network_http_should_be_refused_even_with_the_switch_and_loopback_taken() {
        let mut lan = draft();
        lan["base_url"] = serde_json::json!("http://192.168.1.5:8080");
        let mut loopback = draft();
        loopback["base_url"] = serde_json::json!("http://127.0.0.1:9000/v1");

        assert!(check_save(&save(lan.clone()), id("p-x")).is_err());
        lan["options"] = serde_json::json!({"allow_insecure_http": true});
        let refused = check_save(&save(lan), id("p-x")).unwrap_err();
        assert!(
            refused.message.contains("plain http"),
            "{}",
            refused.message
        );
        assert!(check_save(&save(loopback), id("p-x")).is_ok());
    }

    #[test]
    fn responses_should_always_send_a_bearer_token() {
        let mut draft = draft();
        draft["compat"] = serde_json::json!("openai_responses");
        draft["auth"] = serde_json::json!("x_api_key");

        let checked = check_save(&save(draft), id("p-x")).unwrap();

        assert_eq!(checked.spec.auth, AuthHeader::Bearer);
    }

    #[test]
    fn a_slug_should_be_made_from_the_name_and_be_unique() {
        let none = |_: &str| false;
        let first_taken = |id: &str| id == "p-deep-seek";

        assert_eq!(slug("Deep Seek!", &none).unwrap().as_str(), "p-deep-seek");
        assert_eq!(
            slug("Deep Seek", &first_taken).unwrap().as_str(),
            "p-deep-seek-2"
        );
        assert_eq!(slug("Дипсик", &none).unwrap().as_str(), "p-provider");
        let long = slug(&"x".repeat(100), &none).unwrap();
        assert!(long.as_str().len() <= MAX_PROVIDER_ID_LEN && long.is_custom());
    }
}

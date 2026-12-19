use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use http::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::*;
use crate::oauth::authorization::PendingAuthorization;
use crate::{MemorySecrets, SecretError, SecretSink, SecretSource};

const RESOURCE: &str = "https://mcp.example.test/team/mcp";
const ISSUER: &str = "https://issuer.example.test/tenant";
const TOKEN: &str = "https://token.example.test:8443/tenant/token";
const REGISTER: &str = "https://register.example.test/tenant/register";

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}
fn metadata() -> ConnectorMetadata {
    ConnectorMetadata {
        resource: RESOURCE.into(),
        issuer: ISSUER.into(),
        authorization_response_iss_parameter_supported: true,
        authorization_endpoint: url("https://login.example.test/access"),
        token_endpoint: url(TOKEN),
        registration_endpoint: Some(url(REGISTER)),
    }
}
fn spec() -> ServerSpec {
    ServerSpec::new(
        ServerName::new("selected").unwrap(),
        Transport::Http {
            url: RESOURCE.into(),
            headers: BTreeMap::new(),
            secret_headers: vec!["X-Other".into()],
        },
    )
}
fn client(id: &str) -> RegisteredClient {
    RegisteredClient::provisioned(&spec(), &metadata(), &url(TOKEN), id).unwrap()
}
fn response(status: u16, value: Value) -> Response {
    http::Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .body(value.to_string())
        .unwrap()
        .into()
}
fn tokens(access: &str, refresh: Option<&str>) -> Response {
    let mut fields = json!({"access_token":access,"token_type":"Bearer","expires_in":3600});
    if let Some(refresh) = refresh {
        fields["refresh_token"] = json!(refresh);
    }
    response(200, fields)
}
fn body(request: &Request) -> &[u8] {
    request.body().unwrap().as_bytes().unwrap()
}
fn form(request: &Request) -> BTreeMap<String, String> {
    assert_eq!(request.method(), Method::POST);
    assert_eq!(request.url().as_str(), TOKEN);
    assert!(!request.headers().contains_key(AUTHORIZATION));
    assert_eq!(
        request.headers()[CONTENT_TYPE],
        "application/x-www-form-urlencoded"
    );
    url::form_urlencoded::parse(body(request))
        .into_owned()
        .collect()
}
async fn grant(client: &RegisteredClient, listener: &CallbackListener) -> CodeGrant {
    let m = metadata();
    let (auth, mut pending) =
        PendingAuthorization::begin(&m, &m.authorization_endpoint, &spec(), client, listener)
            .unwrap();
    let params: BTreeMap<_, _> = url(auth.expose_str().unwrap())
        .query_pairs()
        .into_owned()
        .collect();
    let redirect = listener.redirect_uri(&m).unwrap();
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("state", &params["state"])
        .append_pair("code", "fixture-code")
        .append_pair("iss", ISSUER)
        .finish();
    let request = http::Request::get(format!("{}?{query}", redirect.path()))
        .header(HOST, redirect.authority())
        .body(())
        .unwrap();
    pending.callback(&request).unwrap()
}
async fn initial(
    vault: &Vault,
    client: &RegisteredClient,
    listener: &CallbackListener,
    refresh: Option<&str>,
) -> AccessToken {
    exchange_with(vault, client, grant(client, listener).await, async |_| {
        Ok(tokens("access-fixture", refresh))
    })
    .await
    .unwrap()
}
async fn no_post(_: Request) -> Result<Response, TokenError> {
    panic!("unexpected authorization-server POST")
}

#[test]
fn native_client_operations_can_run_on_the_engine_task() {
    fn require_send(_: impl Send) {}
    fn check(
        transport: &TokenClient,
        selected: &ServerSpec,
        metadata: &ConnectorMetadata,
        endpoint: &Url,
        client: &RegisteredClient,
        grant: CodeGrant,
    ) {
        require_send(crate::oauth::discover_with_catalog_metadata(
            selected, ISSUER, None, None,
        ));
        require_send(transport.register_or_restore(selected, metadata, endpoint, endpoint));
        require_send(transport.exchange(client, grant));
        require_send(transport.refresh(client));
    }
    let _ = check;
}

fn registration_owner(directory: &Path) -> TokenClient {
    crate::tls::ensure_provider();
    TokenClient {
        registrations: directory.to_owned(),
        http: Client::builder().no_proxy().build().unwrap(),
        vault: Vault::memory(Arc::new(MemorySecrets::new())),
    }
}

async fn resolve_fixture<Fut>(
    owner: &TokenClient,
    invalidated: Option<&RegisteredClient>,
    post: impl FnOnce(Request) -> Fut,
) -> Result<(RegisteredClient, CallbackListener), TokenError>
where
    Fut: Future<Output = Result<Response, TokenError>>,
{
    registration::resolve(
        owner,
        &spec(),
        &metadata(),
        &url(TOKEN),
        &url(REGISTER),
        invalidated,
        post,
    )
    .await
}

fn registration_reply(request: Request, id: &str) -> Response {
    let mut reply: Value = serde_json::from_slice(body(&request)).unwrap();
    reply["client_id"] = json!(id);
    response(201, reply)
}

#[tokio::test]
async fn native_registration_checks_both_catalog_endpoints_and_the_accepted_redirect() {
    let (spec, m, listener) = (spec(), metadata(), CallbackListener::bind().await.unwrap());
    let redirect = listener.redirect_uri(&m).unwrap();
    let c = register_with(
        &spec,
        &m,
        &url(TOKEN),
        &url(REGISTER),
        &listener,
        async |request| {
            assert_eq!(request.method(), Method::POST);
            assert_eq!(request.url().as_str(), REGISTER);
            assert!(!request.headers().contains_key(AUTHORIZATION));
            let fields: Value = serde_json::from_slice(body(&request)).unwrap();
            assert_eq!(fields["redirect_uris"], json!([redirect.as_str()]));
            assert_eq!(fields["token_endpoint_auth_method"], "none");
            assert_eq!(fields["application_type"], "native");
            assert_eq!(fields["response_types"], json!(["code"]));
            assert_eq!(
                fields["grant_types"],
                json!(["authorization_code", "refresh_token"])
            );
            let mut reply = fields;
            reply["client_id"] = json!("native-id");
            Ok(response(201, reply))
        },
    )
    .await
    .unwrap();
    assert_eq!(c.client_id(), "native-id");
    for (token, registration) in [
        ("https://other.example.test/token", REGISTER),
        (TOKEN, "https://register.example.test/other"),
    ] {
        assert!(matches!(
            register_with(
                &spec,
                &m,
                &url(token),
                &url(registration),
                &listener,
                no_post
            )
            .await,
            Err(TokenError::Binding)
        ));
    }
    for bad in [
        json!({"client_id":"c","redirect_uris":["http://localhost/other"],"token_endpoint_auth_method":"none"}),
        json!({"client_id":"c","redirect_uris":[redirect.as_str()],"token_endpoint_auth_method":"client_secret_basic"}),
        json!({"client_id":"c","redirect_uris":[redirect.as_str()],"token_endpoint_auth_method":"none","client_secret":"discard"}),
    ] {
        assert!(matches!(
            register_with(
                &spec,
                &m,
                &url(TOKEN),
                &url(REGISTER),
                &listener,
                async |_| Ok(response(201, bad.clone()))
            )
            .await,
            Err(TokenError::Registration)
        ));
    }
}

#[tokio::test]
async fn public_client_redeems_only_the_bound_callback_and_bearer_matches_the_actual_request() {
    let mut conflicting = metadata();
    conflicting.token_endpoint = url("https://token.example.test/one?%72esource=other");
    assert!(matches!(
        RegisteredClient::provisioned(&spec(), &conflicting, &conflicting.token_endpoint, "client"),
        Err(TokenError::Binding)
    ));
    let (c, selected, m, listener) = (
        client("client-one"),
        spec(),
        metadata(),
        CallbackListener::bind().await.unwrap(),
    );
    let other = client("client-two");
    let vault = Vault::memory(Arc::new(MemorySecrets::new()));
    assert!(matches!(
        exchange_with(&vault, &other, grant(&c, &listener).await, no_post).await,
        Err(TokenError::Binding)
    ));
    let credential = exchange_with(&vault, &c, grant(&c, &listener).await, async |request| {
        let fields = form(&request);
        assert_eq!(fields.len(), 6);
        assert_eq!(fields["grant_type"], "authorization_code");
        assert_eq!(fields["code"], "fixture-code");
        assert_eq!(fields["code_verifier"].len(), 43);
        assert_eq!(fields["client_id"], "client-one");
        assert_eq!(fields["resource"], RESOURCE);
        assert_eq!(
            fields["redirect_uri"],
            listener.redirect_uri(&m).unwrap().as_str()
        );
        Ok(tokens("access-fixture", None))
    })
    .await
    .unwrap();
    let request = |u: &str| Request::new(Method::POST, url(u));
    let ok = credential
        .authorize(&c, &selected, request(RESOURCE))
        .unwrap();
    assert_eq!(ok.headers()[AUTHORIZATION], "Bearer access-fixture");
    assert!(ok.headers()[AUTHORIZATION].is_sensitive());
    assert!(!format!("{ok:?}").contains("access-fixture"));
    let mut other_host = request(RESOURCE);
    other_host
        .headers_mut()
        .insert(HOST, "other.example.test".parse().unwrap());
    assert!(credential.authorize(&c, &selected, other_host).is_err());
    for wrong in [
        "https://other.example.test/team/mcp",
        "https://mcp.example.test/team/other",
        "https://mcp.example.test:444/team/mcp",
    ] {
        assert!(credential.authorize(&c, &selected, request(wrong)).is_err());
    }
    assert!(
        credential
            .authorize(&other, &selected, request(RESOURCE))
            .is_err()
    );
    let mut wrong_issuer = metadata();
    wrong_issuer.issuer = "https://other.example.test".into();
    let other = RegisteredClient::provisioned(&selected, &wrong_issuer, &url(TOKEN), c.client_id())
        .unwrap();
    assert!(
        credential
            .authorize(&other, &selected, request(RESOURCE))
            .is_err()
    );
    let mut other_server = spec();
    other_server.name = ServerName::new("another").unwrap();
    assert!(
        credential
            .authorize(&c, &other_server, request(RESOURCE))
            .is_err()
    );
    assert!(matches!(
        refresh_with(&vault, &c, no_post).await,
        Err(TokenError::Authorize)
    ));
}

#[tokio::test]
#[cfg(windows)]
async fn reopened_windows_credentials_supply_only_the_rotated_refresh_token() {
    let scratch = crate::credential::tests::Scratch::new();
    let reopen = || Vault::memory(Arc::new(scratch.0.clone()));
    let application = client("windows-roundtrip");
    let listener = CallbackListener::bind().await.unwrap();
    initial(&reopen(), &application, &listener, Some("fixture-first")).await;
    refresh_with(&reopen(), &application, async |request| {
        assert_eq!(form(&request)["refresh_token"], "fixture-first");
        Ok(tokens("fixture-access-one", Some("fixture-second")))
    })
    .await
    .unwrap();
    refresh_with(&reopen(), &application, async |request| {
        assert_eq!(form(&request)["refresh_token"], "fixture-second");
        Ok(tokens("fixture-access-two", None))
    })
    .await
    .unwrap();
    let names = scratch.0.list_names(None).unwrap();
    assert_eq!(names.len(), 1);
    let (server, name) = &names[0];
    let record = scratch.0.get(server, name).unwrap().unwrap();
    let (generation, refresh) = record.expose_str().unwrap().split_once('\n').unwrap();
    assert!(uuid::Uuid::parse_str(generation).is_ok());
    assert_eq!(refresh, "fixture-second");
}

#[tokio::test]
async fn concurrent_refresh_reads_the_rotated_credential_and_omission_preserves_it() {
    let store = Arc::new(MemorySecrets::new());
    let (c, vault, listener) = (
        client("c"),
        Vault::memory(store.clone()),
        CallbackListener::bind().await.unwrap(),
    );
    initial(&vault, &c, &listener, Some("r0")).await;
    let used = std::sync::Mutex::new(Vec::<String>::new());
    let post = async |request| {
        let fields = form(&request);
        assert_eq!(fields["resource"], RESOURCE);
        assert_eq!(fields["grant_type"], "refresh_token");
        assert_eq!(fields["client_id"], "c");
        assert_eq!(fields.len(), 4);
        let mut used = used.lock().unwrap();
        used.push(fields["refresh_token"].clone());
        let next = (used.len() == 1).then_some("r1");
        Ok(tokens("another-access", next))
    };
    let (a, b) = tokio::join!(
        refresh_with(&vault, &c, &post),
        refresh_with(&vault, &c, &post)
    );
    assert!(a.is_ok() && b.is_ok());
    assert!(
        refresh_with(&Vault::memory(store.clone()), &c, &post)
            .await
            .is_ok()
    );
    assert_eq!(*used.lock().unwrap(), ["r0", "r1", "r1"]);
    let names = store.names();
    assert_eq!(names.len(), 1);
    let saved = store.get(&names[0].0, &names[0].1).unwrap().unwrap();
    assert!(saved.expose_str().unwrap().ends_with("\nr1"));
    assert!(!saved.expose_str().unwrap().contains("another-access"));
    assert!(matches!(
        refresh_with(&vault, &client("other"), no_post).await,
        Err(TokenError::Authorize)
    ));
}

#[tokio::test]
async fn cancelled_or_redirected_refresh_never_replays_a_used_token() {
    let (c, vault, listener) = (
        client("c"),
        Vault::memory(Arc::new(MemorySecrets::new())),
        CallbackListener::bind().await.unwrap(),
    );
    initial(&vault, &c, &listener, Some("old")).await;
    let start = Notify::new();
    {
        let op = refresh_with(&vault, &c, async |_| {
            start.notify_one();
            std::future::pending::<Result<Response, TokenError>>().await
        });
        tokio::pin!(op);
        tokio::select! { ()=start.notified()=>{}, _=&mut op=>panic!("unexpected completion") }
    }
    assert!(matches!(
        refresh_with(&vault, &c, no_post).await,
        Err(TokenError::Authorize)
    ));
    initial(&vault, &c, &listener, Some("replacement")).await;
    let result = refresh_with(&vault, &c, async |_| {
        Ok(response(307, json!({"fixture":"never display"})))
    })
    .await;
    assert!(matches!(result, Err(TokenError::Status(307))));
    assert!(matches!(
        refresh_with(&vault, &c, no_post).await,
        Err(TokenError::Authorize)
    ));
}

#[derive(Default)]
struct FailsWrites {
    mem: MemorySecrets,
    fail: AtomicBool,
}
impl SecretSource for FailsWrites {
    fn get(&self, s: &ServerName, n: &str) -> Result<Option<Secret>, SecretError> {
        self.mem.get(s, n)
    }
}
impl SecretSink for FailsWrites {
    fn put(&self, s: &ServerName, n: &str, v: &Secret) -> Result<(), SecretError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err("fixture failure".into());
        }
        self.mem.put(s, n, v)
    }
}

#[tokio::test]
async fn failed_local_commit_can_be_retried_without_reposting_and_cannot_overwrite_a_new_grant() {
    let store = Arc::new(FailsWrites::default());
    let (vault, c, listener) = (
        Vault::memory(store.clone()),
        client("c"),
        CallbackListener::bind().await.unwrap(),
    );
    initial(&vault, &c, &listener, Some("r0")).await;
    for supersede in [false, true] {
        store.fail.store(true, Ordering::SeqCst);
        assert!(matches!(
            refresh_with(&vault, &c, no_post).await,
            Err(TokenError::Storage)
        ));
        store.fail.store(false, Ordering::SeqCst);
        let result = refresh_with(&vault, &c, async |_| {
            store.fail.store(true, Ordering::SeqCst);
            Ok(tokens("private-access", Some("private-refresh")))
        })
        .await;
        let Err(TokenError::SavePending(pending)) = result else {
            panic!("expected recoverable save");
        };
        assert!(!format!("{pending:?}").contains("private"));
        store.fail.store(false, Ordering::SeqCst);
        assert!(matches!(
            refresh_with(&vault, &c, no_post).await,
            Err(TokenError::Authorize)
        ));
        if supersede {
            initial(&vault, &c, &listener, Some("new-login")).await;
            assert!(matches!(vault.retry(*pending), Err(TokenError::Binding)));
        } else {
            assert!(vault.retry(*pending).is_ok());
        }
    }
}

#[tokio::test]
async fn invalid_token_fields_content_types_and_sizes_are_not_published() {
    for value in [
        json!({"access_token":"ok","token_type":"other"}),
        json!({"access_token":"bad token","token_type":"Bearer"}),
        json!({"access_token":"ok","token_type":"Bearer","refresh_token":""}),
        json!({"access_token":"ok","token_type":"Bearer","expires_in":-1}),
        json!({"access_token":"x".repeat(65536),"token_type":"Bearer"}),
    ] {
        assert!(matches!(
            wire::tokens(response(200, value)).await,
            Err(TokenError::Response)
        ));
    }
    let html = http::Response::builder()
        .status(200)
        .header(CONTENT_TYPE, "text/html")
        .body("private".to_owned())
        .unwrap()
        .into();
    assert!(matches!(
        wire::tokens(html).await,
        Err(TokenError::Response)
    ));
}

#[tokio::test]
async fn authorization_is_owned_by_the_named_connector_before_url_and_before_post() {
    let (selected, m, listener) = (spec(), metadata(), CallbackListener::bind().await.unwrap());
    let mut alias = selected.clone();
    alias.name = ServerName::new("same-provider-other-name").unwrap();
    let alpha =
        RegisteredClient::provisioned(&selected, &m, &url(TOKEN), "shared-public-id").unwrap();
    let beta = RegisteredClient::provisioned(&alias, &m, &url(TOKEN), "shared-public-id").unwrap();
    assert!(matches!(
        PendingAuthorization::begin(&m, &m.authorization_endpoint, &alias, &alpha, &listener),
        Err(crate::oauth::authorization::AuthorizationError::Client)
    ));
    let vault = Vault::memory(Arc::new(MemorySecrets::new()));
    assert!(matches!(
        exchange_with(&vault, &beta, grant(&alpha, &listener).await, no_post).await,
        Err(TokenError::Binding)
    ));
}

#[tokio::test]
async fn registration_survives_a_process_restart_and_rebinds_only_the_registered_loopback() {
    const CHILD: &str = "NAVAK_TEST_OAUTH_REGISTRATION_RESTART";
    let (selected, m) = (spec(), metadata());
    if let Ok(first_port) = std::env::var(CHILD) {
        let directory = std::env::current_dir().unwrap();
        assert!(
            directory
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("navak-dcr-fixture-")
        );
        let (client, listener) = resolve_fixture(&registration_owner(&directory), None, no_post)
            .await
            .unwrap();
        assert_eq!(client.client_id(), "registered-fixture");
        let current = listener.redirect_uri(&m).unwrap();
        assert_ne!(current.port().unwrap(), first_port.parse::<u16>().unwrap());
        let (auth, _pending) = PendingAuthorization::begin(
            &m,
            &m.authorization_endpoint,
            &selected,
            &client,
            &listener,
        )
        .unwrap();
        let params: BTreeMap<_, _> = url(auth.expose_str().unwrap())
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(params["redirect_uri"], current.as_str());
        let vault = Vault::memory(Arc::new(MemorySecrets::new()));
        exchange_with(
            &vault,
            &client,
            grant(&client, &listener).await,
            async |request| {
                assert_eq!(form(&request)["redirect_uri"], current.as_str());
                Ok(tokens("local-access", None))
            },
        )
        .await
        .unwrap();
        return;
    }
    let temp = tempfile::Builder::new()
        .prefix("navak-dcr-fixture-")
        .tempdir()
        .unwrap();
    let directory = temp.path();
    let owner = registration_owner(directory);
    let (client, listener) = resolve_fixture(&owner, None, async |request| {
        Ok(registration_reply(request, "registered-fixture"))
    })
    .await
    .unwrap();
    let redirect = listener.redirect_uri(&m).unwrap();
    let child = navak_win::spawn::command(std::env::current_exe().unwrap())
        .arg("--exact").arg("oauth::token::tests::registration_survives_a_process_restart_and_rebinds_only_the_registered_loopback")
        .current_dir(directory).env(CHILD,redirect.port().unwrap().to_string()).output().unwrap();
    assert!(
        child.status.success(),
        "restart fixture failed: {}",
        String::from_utf8_lossy(&child.stdout)
    );
    assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    let mut alias = selected.clone();
    alias.name = ServerName::new("other").unwrap();
    assert!(
        registration::load(directory, &alias, &m, &url(TOKEN), &url(REGISTER))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        registration::load(directory, &selected, &m, &url(TOKEN), &url(REGISTER))
            .unwrap()
            .unwrap()
            .client_id(),
        client.client_id()
    );
    for invalid in [
        format!("http://localhost:13579{}", redirect.path()),
        format!("http://other.test:13579{}", redirect.path()),
        format!("http://127.0.0.1:13579{}", "/other-path"),
        format!("{redirect}?other=true"),
        format!("{redirect}#fragment"),
    ] {
        assert!(!client.accepts_redirect(&url(&invalid)));
    }
    let path = std::fs::read_dir(directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut corrupted: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    corrupted["loopback"] = json!("192.0.2.1");
    std::fs::write(&path, serde_json::to_vec(&corrupted).unwrap()).unwrap();
    assert!(matches!(
        resolve_fixture(&owner, None, no_post).await,
        Err(TokenError::Registration)
    ));
}

#[tokio::test]
async fn proved_unsent_refresh_is_restored_but_an_uncertain_send_cannot_be_replayed() {
    let (c, listener) = (client("owner"), CallbackListener::bind().await.unwrap());
    let store = Arc::new(MemorySecrets::new());
    let vault = Vault::memory(store.clone());
    initial(&vault, &c, &listener, Some("never-sent")).await;
    struct RefuseDns;
    impl reqwest::dns::Resolve for RefuseDns {
        fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
            assert_eq!(name.as_str(), "token.example.test");
            Box::pin(async { Err(std::io::Error::from(std::io::ErrorKind::NotFound).into()) })
        }
    }
    crate::tls::ensure_provider();
    let http = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .dns_resolver(Arc::new(RefuseDns))
        .build()
        .unwrap();
    let transport = TokenClient {
        http,
        vault: Vault::memory(store.clone()),
        registrations: PathBuf::new(),
    };
    assert!(matches!(
        transport.refresh(&c).await,
        Err(TokenError::NotSent)
    ));
    let restarted = Vault::memory(store);
    let interrupted = refresh_with(&restarted, &c, async |request| {
        assert_eq!(form(&request)["refresh_token"], "never-sent");
        Err(TokenError::Transport)
    })
    .await;
    assert!(matches!(interrupted, Err(TokenError::Transport)));
    assert!(matches!(
        refresh_with(&vault, &c, no_post).await,
        Err(TokenError::Authorize)
    ));
}

#[tokio::test]
async fn oversized_refresh_allows_temporary_access_and_clears_any_previous_account() {
    let (c, listener) = (client("owner"), CallbackListener::bind().await.unwrap());
    let store = Arc::new(MemorySecrets::new());
    let vault = Vault::memory(store.clone());
    let at_limit = "r".repeat(navak_win::credential::MAX_SECRET_LEN - 37);
    let oversized = format!("{at_limit}r");
    for rotation in [false, true] {
        assert_eq!(
            initial(&vault, &c, &listener, Some(&at_limit))
                .await
                .refresh_status(),
            RefreshStatus::Stored
        );
        let issued = if rotation {
            refresh_with(&vault, &c, async |_| {
                Ok(tokens("ephemeral-access", Some(&oversized)))
            })
            .await
        } else {
            exchange_with(&vault, &c, grant(&c, &listener).await, async |_| {
                Ok(tokens("ephemeral-access", Some(&oversized)))
            })
            .await
        }
        .unwrap();
        assert_eq!(issued.refresh_status(), RefreshStatus::TooLarge);
        assert!(
            issued
                .authorize(&c, &spec(), Request::new(Method::POST, url(RESOURCE)))
                .unwrap()
                .headers()[AUTHORIZATION]
                .is_sensitive()
        );
        assert!(matches!(
            refresh_with(&Vault::memory(store.clone()), &c, no_post).await,
            Err(TokenError::Authorize)
        ));
    }
    let broken = Arc::new(FailsWrites::default());
    let vault = Vault::memory(broken.clone());
    initial(&vault, &c, &listener, Some("old-account")).await;
    let result = exchange_with(&vault, &c, grant(&c, &listener).await, async |_| {
        broken.fail.store(true, Ordering::SeqCst);
        Ok(tokens("still-valid", Some(&oversized)))
    })
    .await;
    let Err(TokenError::SavePending(marker)) = result else {
        panic!("expected small marker");
    };
    let restarted = Vault::memory(broken.clone());
    let persisted = restarted.read(&Key::new(&c)).unwrap().unwrap();
    assert_eq!(persisted.refresh.unwrap().expose_str(), Some("old-account"));
    broken.fail.store(false, Ordering::SeqCst);
    let access = vault.retry(*marker).unwrap();
    assert_eq!(access.refresh_status(), RefreshStatus::TooLarge);
    let authorized = access
        .authorize(&c, &spec(), Request::new(Method::POST, url(RESOURCE)))
        .unwrap();
    assert_eq!(authorized.headers()[AUTHORIZATION], "Bearer still-valid");
    assert!(matches!(
        refresh_with(&restarted, &c, no_post).await,
        Err(TokenError::Authorize)
    ));
}

#[tokio::test]
async fn registration_prepares_the_destination_before_sending() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("registrations");
    let owner = registration_owner(&directory);
    let result = resolve_fixture(&owner, None, async |_| {
        assert!(
            directory.is_dir(),
            "registration POST preceded local preflight"
        );
        Err(TokenError::Transport)
    })
    .await;
    assert!(matches!(result, Err(TokenError::Transport)));
    std::fs::remove_dir(&directory).unwrap();
    std::fs::write(&directory, b"fixture").unwrap();
    assert!(matches!(
        resolve_fixture(&owner, None, no_post).await,
        Err(TokenError::Storage)
    ));
}

#[tokio::test]
async fn received_registration_retries_local_publication_and_refuses_a_newer_record() {
    let temp = tempfile::tempdir().unwrap();
    for supersede in [false, true] {
        let directory = temp
            .path()
            .join(if supersede { "superseded" } else { "recovered" });
        let parked = temp.path().join("parked");
        let owner = registration_owner(&directory);
        let posts = AtomicUsize::new(0);
        let outcome = resolve_fixture(&owner, None, async |request| {
            posts.fetch_add(1, Ordering::SeqCst);
            std::fs::rename(&directory, &parked).unwrap();
            std::fs::write(&directory, b"temporarily unwritable").unwrap();
            Ok(registration_reply(request, "issued-fixture"))
        })
        .await;
        let Err(TokenError::RegistrationPending(pending)) = outcome else {
            panic!("expected the received registration to survive local failure");
        };
        let Err(TokenError::RegistrationPending(pending)) = owner.retry_registration(pending).await
        else {
            panic!("ongoing storage failure must retain the same registration");
        };
        std::fs::remove_file(&directory).unwrap();
        std::fs::rename(&parked, &directory).unwrap();
        let other = registration_owner(&directory);
        let expected = if supersede {
            resolve_fixture(&other, None, async |request| {
                Ok(registration_reply(request, "later-fixture"))
            })
            .await
            .unwrap();
            assert!(matches!(
                owner.retry_registration(pending).await,
                Err(TokenError::Binding)
            ));
            "later-fixture"
        } else {
            let (client, listener) = owner.retry_registration(pending).await.unwrap();
            assert!(client.accepts_redirect(&listener.redirect_uri(&metadata()).unwrap()));
            "issued-fixture"
        };
        let (restored, _) = resolve_fixture(&other, None, no_post).await.unwrap();
        assert_eq!(restored.client_id(), expected);
        assert_eq!(posts.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn concurrent_invalidation_replaces_only_the_expected_registration() {
    let temp = tempfile::tempdir().unwrap();
    let first = registration_owner(temp.path());
    let second = registration_owner(temp.path());
    let (invalidated, _) = resolve_fixture(&first, None, async |req| {
        Ok(registration_reply(req, "invalidated"))
    })
    .await
    .unwrap();
    let posts = AtomicUsize::new(0);
    let replacement = async |req| {
        posts.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        Ok(registration_reply(req, "replacement"))
    };
    let (a, b) = tokio::join!(
        resolve_fixture(&first, Some(&invalidated), &replacement),
        resolve_fixture(&second, Some(&invalidated), &replacement),
    );
    assert!(matches!(
        (a, b),
        (Ok(_), Err(TokenError::Binding)) | (Err(TokenError::Binding), Ok(_))
    ));
    assert_eq!(posts.load(Ordering::SeqCst), 1);
    assert!(matches!(
        second
            .replace_invalid_registration(
                &spec(),
                &metadata(),
                &url(TOKEN),
                &url(REGISTER),
                &invalidated
            )
            .await,
        Err(TokenError::Binding)
    ));
    let (current, _) = resolve_fixture(&second, None, no_post).await.unwrap();
    assert_eq!(current.client_id(), "replacement");
    let (reissued, _) = resolve_fixture(&second, Some(&current), async |req| {
        Ok(registration_reply(req, invalidated.client_id()))
    })
    .await
    .unwrap();
    assert_eq!(reissued.client_id(), invalidated.client_id());
    assert!(matches!(
        resolve_fixture(&first, Some(&invalidated), no_post).await,
        Err(TokenError::Binding)
    ));
}

#[tokio::test]
async fn storage_failure_after_a_proved_unsent_refresh_can_be_retried_locally() {
    let (c, listener) = (client("owner"), CallbackListener::bind().await.unwrap());
    crate::tls::ensure_provider();
    let store = Arc::new(FailsWrites::default());
    let vault = Vault::memory(store.clone());
    for supersede in [false, true] {
        initial(&vault, &c, &listener, Some("original")).await;
        let value = refresh_with(&vault, &c, async |_| {
            store.fail.store(true, Ordering::SeqCst);
            Err(TokenError::NotSent)
        })
        .await;
        let Err(TokenError::RestorePending(pending)) = value else {
            panic!("missing local restoration");
        };
        store.fail.store(false, Ordering::SeqCst);
        if supersede {
            initial(&vault, &c, &listener, Some("separate-login")).await;
        }
        let transport = TokenClient {
            http: Client::builder().no_proxy().build().unwrap(),
            registrations: PathBuf::new(),
            vault: Vault::memory(store.clone()),
        };
        let restored = transport.retry_restore(pending).await;
        if supersede {
            assert!(matches!(restored, Err(TokenError::Binding)));
        } else {
            restored.unwrap();
        }
        let expected = if supersede {
            "separate-login"
        } else {
            "original"
        };
        refresh_with(&vault, &c, async |request| {
            assert_eq!(form(&request)["refresh_token"], expected);
            Ok(tokens("current", None))
        })
        .await
        .unwrap();
    }
}

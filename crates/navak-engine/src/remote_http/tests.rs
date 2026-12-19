use super::*;

use navak_ipc::{
    Call, ConnectionContext, EventBus, Handler, PROTOCOL_VERSION, RpcError, Server, ServerConfig,
};
use navak_remote::SocketConnections;
use navak_store::{Db, Store};
use serde_json::Value;
use std::{net::SocketAddr, process::Stdio};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const ORIGIN_URL: &str = "https://phone.test";

fn devices() -> Devices {
    Devices::new(
        Store::spawn(Db::open_in_memory().unwrap()).unwrap(),
        Arc::new(SocketConnections::default()),
    )
}

struct DesktopHandler(Devices);

impl Handler for DesktopHandler {
    async fn handle(
        &self,
        call: Call,
        ctx: ConnectionContext,
    ) -> Result<navak_ipc::Reply, RpcError> {
        match call {
            Call::DevicesRevoke(id) => self.0.revoke(id).await.map(navak_ipc::Reply::DeviceRevoked),
            call => self.0.pairing_call(call, ctx).await,
        }
    }
}

// The ordinary IPC test helper runs as a separate Windows process. Only its
// canonical path in this disposable install qualifies for desktop operations.
struct Desktop {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    server: tokio::task::JoinHandle<Result<(), navak_ipc::ServeError>>,
    stop: CancellationToken,
    _install: tempfile::TempDir,
}

impl Desktop {
    async fn start(devices: Devices) -> Self {
        let install = tempfile::tempdir().unwrap();
        let caller = std::env::current_exe()
            .unwrap()
            .ancestors()
            .skip(1)
            .map(|dir| dir.join("examples/pipe_caller.exe"))
            .find(|p| p.is_file())
            .expect("build navak-ipc --example pipe_caller in the same Cargo target");
        let desktop = install.path().join("navak-app.exe");
        std::fs::copy(caller, &desktop).unwrap();
        let mut config = ServerConfig::new("test");
        let pipe = format!(r"\\.\pipe\navak-phone-test-{}", uuid::Uuid::new_v4());
        config.pipe_name.clone_from(&pipe);
        config.roles = Some(Arc::new(navak_ipc::roles::JobRoles::new(
            navak_win::pipe_peer::InstallDirs::new([install.path().to_owned()]),
        )));
        let server = Server::bind(config, EventBus::new()).unwrap();
        let stop = CancellationToken::new();
        let server = tokio::spawn(server.serve(
            Arc::new(DesktopHandler(devices)),
            stop.clone().cancelled_owned(),
        ));
        let mut child = Command::from(navak_win::spawn::command(&desktop))
            .arg(&pipe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        input.write_all(b"connect\n").await.unwrap();
        let mut peer = Self {
            child,
            input,
            output,
            server,
            stop,
            _install: install,
        };
        peer.rpc("hello", json!({"protocol_version":PROTOCOL_VERSION,"client_name":"fixture","client_version":"0"})).await;
        peer
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let mut line =
            serde_json::to_vec(&json!({"id":1,"method":method,"params":params})).unwrap();
        line.push(b'\n');
        self.input.write_all(&line).await.unwrap();
        self.input.flush().await.unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(5), self.output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert!(
            answer.get("error").is_none(),
            "desktop call {method} failed"
        );
        answer.get("result").unwrap().clone()
    }

    async fn close(mut self) {
        drop(self.input);
        assert!(self.child.wait().await.unwrap().success());
        self.stop.cancel();
        self.server.await.unwrap().unwrap();
    }
}

struct Phone {
    client: reqwest::Client,
    addr: SocketAddr,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Phone {
    async fn start(devices: Devices) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = socket.local_addr().unwrap();
        let pairing = devices.activate_pairing(ORIGIN_URL).unwrap();
        let stop = CancellationToken::new();
        let task = tokio::spawn(serve(
            socket,
            ORIGIN_URL.into(),
            devices,
            pairing,
            None,
            stop.clone(),
        ));
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            addr,
            stop,
            task,
            client,
        }
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("http://{}{path}", self.addr))
            .header("host", "phone.test")
    }

    async fn post(&self, path: &str, data: &Value) -> reqwest::Response {
        self.request(Method::POST, path)
            .header("origin", ORIGIN_URL)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(data).unwrap())
            .send()
            .await
            .unwrap()
    }

    fn session(&self, cookie: &str, proof: &str) -> reqwest::RequestBuilder {
        self.request(Method::GET, "/v1/device")
            .header("sec-fetch-site", "same-origin")
            .header("cookie", cookie)
            .header("x-navak-device-proof", proof)
    }

    async fn close(self) {
        self.stop.cancel();
        self.task.await.unwrap();
    }
}

async fn body(response: reqwest::Response) -> Value {
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_desktop_confirmed_phone_collects_one_cookie_and_loses_access_on_revocation() {
    let devices = devices();
    let mut desktop = Desktop::start(devices.clone()).await;
    assert!(desktop.rpc("pairing.list", Value::Null).await["origin"].is_null());
    let phone = Phone::start(devices).await;
    let offer = desktop
        .rpc("pairing.offer", json!({"origin":ORIGIN_URL}))
        .await;
    let width = offer["qr_width"].as_u64().unwrap() as usize;
    assert!(width >= 21 && offer["qr_modules"].as_array().unwrap().len() == width * width);
    let claim = phone
        .post(
            "/v1/pair/claim",
            &json!({"code":offer["code"],"name":"Test phone","key_hex":"11".repeat(32)}),
        )
        .await;
    assert_eq!(claim.status(), StatusCode::OK);
    let claim = body(claim).await;
    let id = claim["pairing_id"].as_str().unwrap();
    assert!(offer["id"] == id);
    let proof = claim["claim_secret"].as_str().unwrap();
    let status_url = format!("/v1/pair/status?id={id}");
    let status = |secret: &str| {
        phone
            .request(Method::GET, &status_url)
            .header("sec-fetch-site", "same-origin")
            .header("x-claim-secret", secret)
    };
    assert_eq!(
        status(&"0".repeat(64)).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let pending = body(status(proof).send().await.unwrap()).await;
    assert_eq!(pending["state"], "awaiting_confirmation");
    assert!(pending["check_code"] == claim["check_code"]);
    let finish = json!({"pairing_id":id,"claim_secret":proof});
    let early = phone.post("/v1/pair/finish", &finish).await;
    assert_eq!(early.status(), StatusCode::NOT_FOUND);
    assert!(!early.headers().contains_key(SET_COOKIE));
    let list = desktop.rpc("pairing.list", Value::Null).await;
    let shown = &list["pairings"][0];
    assert!(shown["id"] == id && shown["state"]["check_code"] == claim["check_code"]);
    desktop
        .rpc(
            "pairing.confirm",
            json!({"id":id, "key_fingerprint":shown["state"]["key_fingerprint"],
        "check_code":shown["state"]["check_code"], "scopes":["read"]}),
        )
        .await;
    let confirmed = body(status(proof).send().await.unwrap()).await;
    assert_eq!(confirmed["state"], "confirmed");
    let issued = phone.post("/v1/pair/finish", &finish).await;
    assert_eq!(issued.status(), StatusCode::OK);
    let cookie = issued
        .headers()
        .get(SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let mut parts = cookie.split(';').map(str::trim);
    let credential = parts.next().unwrap();
    let attributes: Vec<_> = parts.collect();
    assert!(
        credential
            .strip_prefix("navak_device=")
            .is_some_and(|s| hex(s, 32))
    );
    for flag in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/v1"] {
        assert!(
            attributes.contains(&flag),
            "missing cookie attribute {flag}"
        );
    }
    let grant = body(issued).await;
    let device = grant["device_id"].as_str().unwrap();
    let origin_proof = grant["origin_proof"].as_str().unwrap();
    assert!(hex(device, 32) && hex(origin_proof, 32) && grant.as_object().unwrap().len() == 2);
    for (cookie, proof) in [
        (credential, ""),
        ("", origin_proof),
        (credential, "invalid"),
    ] {
        assert_eq!(
            phone.session(cookie, proof).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let duplicate = phone.post("/v1/pair/finish", &finish).await;
    assert_eq!(duplicate.status(), StatusCode::NOT_FOUND);
    assert!(!duplicate.headers().contains_key(SET_COOKIE));
    let info = phone
        .session(credential, origin_proof)
        .send()
        .await
        .unwrap();
    assert_eq!(info.status(), StatusCode::OK);
    assert!(body(info).await == json!({"device_id":device,"name":"Test phone","scopes":["read"]}));
    assert_eq!(
        phone
            .session(&format!("{credential}; {credential}"), origin_proof)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    desktop.rpc("devices.revoke", json!({"id":device})).await;
    assert_eq!(
        phone
            .session(credential, origin_proof)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    phone.close().await;
    assert!(desktop.rpc("pairing.list", Value::Null).await["origin"].is_null());
    desktop.close().await;
}

// Use the real SQLite store with two previously paired phones. The HTTP
// operations below can only identify a phone from its credential.
fn paired_phones() -> (Devices, Store, [(String, String); 2]) {
    use navak_remote::{
        Clock, Device, DeviceId, DeviceKey, DeviceStore, DeviceToken, OsEntropy, Scope, SystemClock,
    };
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let credentials = ["One", "Two"].map(|name| {
        let token = DeviceToken::generate(&OsEntropy).unwrap();
        let now = SystemClock.now();
        store
            .insert(Device {
                id: DeviceId::generate(&OsEntropy).unwrap(),
                name: name.into(),
                key: DeviceKey::from_bytes(&[1; 32]).unwrap(),
                token_hash: token.hash(),
                scopes: [Scope::Read].into_iter().collect(),
                created_at: now,
                last_seen_at: now,
                revoked_at: None,
            })
            .unwrap();
        {
            let (cookie, proof) = token.expose().split_at(32);
            (format!("navak_device={cookie}"), proof.to_owned())
        }
    });
    (
        Devices::new(store.clone(), Arc::new(SocketConnections::default())),
        store,
        credentials,
    )
}

#[tokio::test]
async fn forgetting_on_the_phone_clears_only_its_cookie_and_preserves_both_grants() {
    use navak_remote::DeviceStore;
    let (devices, store, credentials) = paired_phones();
    let phone = Phone::start(devices).await;
    let route = "/v1/device/forget";
    let before = store.list().unwrap();
    let post = |origin: &str, body: &str| {
        phone
            .request(Method::POST, route)
            .header("origin", origin)
            .header("content-type", "application/json")
            .body(body.to_owned())
    };
    for (request, expected) in [
        (post("https://elsewhere.test", "{}"), StatusCode::FORBIDDEN),
        (
            phone
                .request(Method::POST, route)
                .header("content-type", "application/json")
                .body("{}"),
            StatusCode::FORBIDDEN,
        ),
        (post(ORIGIN_URL, "[]"), StatusCode::BAD_REQUEST),
        (
            post(ORIGIN_URL, &json!({"id":before[1].id}).to_string()),
            StatusCode::BAD_REQUEST,
        ),
        (
            phone
                .client
                .post(format!("http://{}{route}", phone.addr))
                .header("host", "elsewhere.test")
                .header("origin", ORIGIN_URL)
                .header("content-type", "application/json")
                .body("{}"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let denied = request
            .header("cookie", credentials[0].0.as_str())
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), expected);
        assert!(!denied.headers().contains_key(SET_COOKIE));
    }
    for credential in [Some(&credentials[0].0), Some(&credentials[0].0), None] {
        let mut request = post(ORIGIN_URL, "{}");
        if let Some(cookie) = credential {
            request = request.header("cookie", cookie.as_str());
        }
        let reply = request.send().await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let headers = reply.headers().get_all(SET_COOKIE);
        assert_eq!(headers.iter().count(), 1);
        let parts: Vec<_> = headers
            .iter()
            .next()
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .map(str::trim)
            .collect();
        assert_eq!(parts[0], "navak_device=");
        for required in [
            "Secure",
            "HttpOnly",
            "SameSite=Strict",
            "Path=/v1",
            "Max-Age=0",
        ] {
            assert!(parts.contains(&required));
        }
        assert!(
            !parts
                .iter()
                .any(|attr| attr.to_ascii_lowercase().starts_with("domain="))
        );
        assert_eq!(body(reply).await, json!({}));
    }
    assert!(store.list().unwrap() == before);
    let cleared = phone
        .request(Method::GET, "/v1/device")
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), StatusCode::UNAUTHORIZED);
    for (cookie, proof) in &credentials {
        assert_eq!(
            phone.session(cookie, proof).send().await.unwrap().status(),
            StatusCode::OK
        );
    }
    phone.close().await;
}

#[tokio::test]
async fn anonymous_proxy_lockout_does_not_block_either_paired_phone() {
    let (devices, _store, credentials) = paired_phones();
    let phone = Phone::start(devices).await;
    let attempts = navak_remote::LimitConfig::default().max_failures;
    for i in 0..attempts {
        let denied = phone
            .session(&format!("navak_device={i:032x}"), &"0".repeat(32))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    }
    for (cookie, proof) in &credentials {
        let locked = phone
            .session(&format!("navak_device={attempts:032x}"), &"0".repeat(32))
            .header("x-forwarded-for", "192.0.2.1")
            .send()
            .await
            .unwrap();
        assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            locked.headers()["retry-after"]
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                > 0
        );
        assert!(!locked.headers().contains_key(SET_COOKIE));
        assert_eq!(
            phone.session(cookie, proof).send().await.unwrap().status(),
            StatusCode::OK
        );
    }
    phone.close().await;
}

mod push;
mod reads;
mod send;

#[tokio::test]
async fn disabled_phone_listener_does_not_try_to_claim_an_occupied_port() {
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut config = RemoteConfig {
        port: held.local_addr().unwrap().port(),
        public_origin: ORIGIN_URL.into(),
        ..RemoteConfig::default()
    };
    assert!(
        Listener::start(&config, &devices())
            .await
            .unwrap()
            .is_none()
    );
    config.enabled = true;
    assert!(Listener::start(&config, &devices()).await.is_err());
}

#[tokio::test]
async fn loopback_serves_only_its_assets_and_checks_origin_and_post_size() {
    let phone = Phone::start(devices()).await;
    for (path, mime) in [
        ("/pair", "text/html"),
        ("/js/views/pair.js", "text/javascript"),
        ("/sw.js", "text/javascript"),
        ("/js/notices.js", "text/javascript"),
        ("/app.css", "text/css"),
    ] {
        let response = phone.request(Method::GET, path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers()[CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with(mime)
        );
        let csp = response.headers()["content-security-policy"]
            .to_str()
            .unwrap();
        for directive in [
            "default-src 'none'",
            "script-src 'self'",
            "worker-src 'self'",
            "frame-ancestors 'none'",
        ] {
            assert!(csp.contains(directive));
        }
        assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
        assert!(!response.bytes().await.unwrap().is_empty());
    }
    assert_eq!(
        phone
            .request(Method::GET, "/Cargo.toml")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let wrong = phone
        .request(Method::POST, "/v1/pair/claim")
        .header("origin", "https://elsewhere.test")
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
    let huge = phone
        .request(Method::POST, "/v1/pair/claim")
        .header("origin", ORIGIN_URL)
        .header("content-type", "application/json")
        .body(vec![b' '; MAX_BODY + 1])
        .send()
        .await
        .unwrap();
    assert_eq!(huge.status(), StatusCode::PAYLOAD_TOO_LARGE);
    phone.close().await;
}

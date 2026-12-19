//! A signed WIT panel, the private host, the owner's IPC connection and durable revocation.
use super::*;
use navak_ipc::{
    Call, Client, ClientConfig, ConnectionContext, EventBus, Handler, Reply as IpcReply, Server,
    ServerConfig,
};
use navak_plugins::http_fetch::FetchAnswer;
use navak_win::offline_tls::ServerTrust;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Notify;

mod endpoint;

const HOST: &str = "alpha.fetch.test";
const ACCEPTED: &str = "accepted palette body";
const WITHHELD: &str = "text retained until revocation";
tokio::task_local! {pub(super) static ACTIVE: Arc<Fixture>;}

pub(super) struct Fixture {
    address: SocketAddr,
    pub(super) trust: ServerTrust,
    resolutions: AtomicUsize,
    pause: AtomicBool,
    buffered: Notify,
    resume: Notify,
    releases: Mutex<Vec<(bool, bool, u32)>>,
    guest_text: Mutex<Vec<String>>,
}

impl Fixture {
    pub(super) fn resolve_local(
        &self,
        host: &str,
        port: u16,
    ) -> Result<Vec<SocketAddr>, FetchAnswer> {
        self.resolutions.fetch_add(1, Ordering::SeqCst);
        if host != HOST || port != self.address.port() || !self.address.ip().is_loopback() {
            return Err(FetchAnswer::Denied);
        }
        Ok(vec![self.address])
    }
}

pub(super) async fn after_buffered() {
    if let Ok(fixture) = ACTIVE.try_with(Arc::clone)
        && fixture.pause.swap(false, Ordering::SeqCst)
    {
        fixture.buffered.notify_one();
        fixture.resume.notified().await;
    }
}

pub(super) fn observe_release(released: bool, host_live_before_deadline: bool, pid: u32) {
    let _ = ACTIVE.try_with(|f| {
        f.releases
            .lock()
            .unwrap()
            .push((released, host_live_before_deadline, pid))
    });
}

pub(super) fn observe_guest_reply(reply: &Reply) {
    if let Reply::Panel { panel } = reply
        && let navak_plugins::Node::Text { text } = &panel.root
    {
        let _ = ACTIVE.try_with(|f| f.guest_text.lock().unwrap().push(text.clone()));
    }
}

struct Owner {
    service: Plugins,
    fixture: Arc<Fixture>,
}

impl Handler for Owner {
    async fn handle(&self, call: Call, ctx: ConnectionContext) -> Result<IpcReply, RpcError> {
        let Call::Plugins(request) = call else {
            return Err(unavailable());
        };
        ctx.if_registered_owner(|| ()).ok_or_else(unavailable)?;
        let invocation = self.service.apply_connected(request, ctx);
        ACTIVE
            .scope(Arc::clone(&self.fixture), invocation)
            .await
            .map(|r| IpcReply::Plugins(Box::new(r)))
    }
}

async fn connect(pipe: &str) -> Client {
    let mut config = ClientConfig::new("installed-http-test", "1");
    config.pipe_name = pipe.to_owned();
    Client::connect_with(config).await.unwrap()
}

async fn package_info(client: &Client, req: PluginRequest) -> PluginInfo {
    let PluginResult::Package { plugin } = client.plugins(req).await.unwrap() else {
        panic!("expected installed package")
    };
    plugin
}

fn signed_fixture(folder: &Path, port: u16) -> String {
    use navak_update::testing::TestKey;
    let input = std::env::var_os("NAVAK_PLUGIN_HTTP_WASM")
        .expect("run via installed_https_panel_uses_the_registered_owner_and_local_tls");
    let mut wasm = std::fs::read(input).unwrap();
    let original = b"https://api.example.test/value#local";
    let address = format!("https://{HOST}:{port:05}/value");
    assert_eq!(address.len(), original.len());
    let offsets: Vec<_> = wasm
        .windows(original.len())
        .enumerate()
        .filter_map(|(i, w)| (w == original).then_some(i))
        .collect();
    assert_eq!(
        offsets.len(),
        1,
        "expected one data field in the standard WIT fixture"
    );
    // Replace only the fixed-width URL data field, before computing the signature.
    wasm[offsets[0]..offsets[0] + address.len()].copy_from_slice(address.as_bytes());
    let key = TestKey::generate().unwrap();
    std::fs::write(
        folder.join("plugins.toml"),
        format!(
            "[[publishers]]\nid='tester'\npublic_key='{}'\n",
            key.public_base64()
        ),
    )
    .unwrap();
    let manifest=b"format=1\nid='palette'\nname='Installed HTTPS'\nversion='1.0.0'\napi='0.1.0'\npublisher='tester'\n[[commands]]\nid='check'\ntitle='Check'\n[[panels]]\nid='count'\ntitle='Count'\n[[panels]]\nid='blocked'\ntitle='Blocked'\n[permissions]\nhttp_hosts=['alpha.fetch.test']\n[limits]\ncall_timeout_ms=2000\n";
    let archive = folder.join("fixture.navakplugin");
    std::fs::write(
        &archive,
        crate::plugins::tests::package(&key, manifest, &wasm),
    )
    .unwrap();
    archive.to_str().unwrap().to_owned()
}

fn render(review: &str, panel: &str) -> PluginRequest {
    PluginRequest::RenderPanel {
        id: "palette".into(),
        review: review.into(),
        panel: panel.into(),
    }
}

fn enable(review: String, enabled: bool) -> PluginRequest {
    PluginRequest::SetEnabled {
        id: "palette".into(),
        review,
        enabled,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via installed_https_panel_uses_the_registered_owner_and_local_tls with its matching packaged host"]
async fn signed_https_crosses_the_host_and_stops_at_revocation() {
    let folder = tempfile::tempdir().unwrap();
    let endpoint = endpoint::Endpoint::start().await;
    let ca = include_bytes!("http_transport/fixtures/ca.der").to_vec();
    let fixture = Arc::new(Fixture {
        address: endpoint.address,
        trust: ServerTrust::isolated(vec![ca.clone()], vec![ca], vec![]),
        resolutions: AtomicUsize::new(0),
        pause: AtomicBool::new(false),
        buffered: Notify::new(),
        resume: Notify::new(),
        releases: Mutex::default(),
        guest_text: Mutex::default(),
    });
    let path = signed_fixture(folder.path(), endpoint.address.port());
    let db = folder.path().join("store.db");
    let store = Store::open(&db).unwrap();
    let service = Plugins::new(store, folder.path(), crate::secrets::Masking::detached());
    let pipe = format!(r"\\.\pipe\navak-installed-http-{}", uuid::Uuid::new_v4());
    let mut server_config = ServerConfig::new(env!("CARGO_PKG_VERSION"));
    server_config.pipe_name.clone_from(&pipe);
    server_config.roles = Some(Arc::new(navak_ipc::roles::JobRoles::of_install()));
    let server = Server::bind(server_config, EventBus::new()).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let handler = Arc::new(Owner {
        service,
        fixture: Arc::clone(&fixture),
    });
    let worker = tokio::spawn(server.serve(handler, async {
        let _ = stopped.await;
    }));
    let invoke = connect(&pipe).await;
    let manage = connect(&pipe).await;
    let inspected = package_info(&manage, PluginRequest::Inspect { path: path.clone() }).await;
    let saved = package_info(
        &manage,
        PluginRequest::Install {
            path,
            review: inspected.review,
        },
    )
    .await;
    let active = package_info(&manage, enable(saved.review, true)).await;
    assert!(active.enabled);
    let PluginResult::Panel { panel } = invoke
        .plugins(render(&active.review, "count"))
        .await
        .unwrap()
    else {
        panic!("missing panel")
    };
    assert!(panel["root"]["text"] == ACCEPTED);
    let PluginResult::Panel { panel } = invoke
        .plugins(render(&active.review, "blocked"))
        .await
        .unwrap()
    else {
        panic!("missing refused panel")
    };
    assert_eq!(panel["root"]["text"], "denied");
    assert_eq!(endpoint.requests.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.resolutions.load(Ordering::SeqCst), 1);
    fixture.pause.store(true, Ordering::SeqCst);
    let request = render(&active.review, "count");
    let pending = tokio::spawn(async move { invoke.plugins(request).await });
    tokio::time::timeout(Duration::from_secs(10), fixture.buffered.notified())
        .await
        .expect("host did not buffer the second HTTPS body");
    let disabled = package_info(&manage, enable(active.review, false)).await;
    fixture.resume.notify_one();
    assert!(!disabled.enabled);
    let error = pending
        .await
        .unwrap()
        .expect_err("revoked invocation must not publish an owner panel");
    assert!(matches!(error,navak_ipc::ClientError::Rpc(ref e) if e.code == ErrorCode::Conflict));
    assert!(!error.to_string().contains(WITHHELD));
    assert_eq!(endpoint.requests.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.resolutions.load(Ordering::SeqCst), 2);
    let guest = fixture.guest_text.lock().unwrap().clone();
    assert!(guest == [ACCEPTED, "denied", "denied"]);
    let decisions = fixture.releases.lock().unwrap().clone();
    assert!(
        matches!(decisions.as_slice(),[(true,true,p),(false,true,q)] if *p!=std::process::id() && *q!=std::process::id())
    );
    let stored = Store::open(&db)
        .unwrap()
        .call(|db| db.plugin_record("palette"))
        .await
        .unwrap()
        .unwrap();
    assert!(!record(&stored).unwrap().enabled);
    let _ = stop.send(());
    worker.await.unwrap().unwrap();
}

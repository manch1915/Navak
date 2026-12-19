//! The gateway's connection to one MCP server: a child process or an HTTP endpoint.

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::Duration;

use http::{HeaderName, HeaderValue};
use navak_core::mcp::{ServerName, ServerSpec, Transport};
use navak_win::pipe_peer::new_agent_job;
use navak_win::{CREATE_SUSPENDED, Job, resume_process};
use rmcp::ClientHandler;
use rmcp::model::{
    ClientCapabilities, ClientConfig, Implementation, ProgressNotificationParam, ProtocolVersion,
};
use rmcp::service::{
    ClientInitializeError, NotificationContext, Peer, RoleClient, RunningService, ServiceExt,
};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::{
    AuthRequiredError, InsufficientScopeError, StreamableHttpClientTransportConfig,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

pub(crate) mod oauth;

use crate::secret::{Secret, SecretSource, require, text};
use crate::slot::Slot;
use crate::spec::resolve_program;
use crate::{Error, Result};

/// How long a stopping server gets to exit on its own after its stdin closes.
const GRACEFUL_EXIT: Duration = Duration::from_millis(1500);
/// How long to wait for the process to be gone after the job was terminated.
const KILL_WAIT: Duration = Duration::from_secs(3);
/// Memory budget for draining stderr, even when the server sends no line breaks.
const STDERR_BUFFER_BYTES: usize = 1000;
const NO_CREDENTIALS: &str = "no-secrets-v1";

/// Versions of exactly the records supplied to the transport. Only store metadata
/// enters the digest, never the values or a derivation of the values.
#[derive(Default)]
struct CredentialRecords(BTreeMap<String, Option<String>>);

impl CredentialRecords {
    fn read(
        &mut self,
        secrets: &dyn SecretSource,
        server: &ServerName,
        name: &str,
    ) -> Result<Secret> {
        let (value, revision) = require(secrets, server, name)?;
        self.0
            .insert(name.to_owned(), revision.filter(|r| !r.is_empty()));
        Ok(value)
    }

    fn revision(self) -> Option<String> {
        use sha2::{Digest as _, Sha256};
        if self.0.is_empty() {
            return Some(NO_CREDENTIALS.to_owned());
        }
        let mut digest = Sha256::new();
        for (name, revision) in self.0 {
            for field in [name, revision?] {
                digest.update((field.len() as u64).to_be_bytes());
                digest.update(field.as_bytes());
            }
        }
        Some(format!("credentials-v1:{:x}", digest.finalize()))
    }
}

/// The revision a new connection would use, read independently of a running server.
pub(crate) async fn current_credential_revision(
    spec: &ServerSpec,
    secrets: Arc<dyn SecretSource>,
) -> Option<String> {
    let names = match &spec.transport {
        Transport::Stdio { secret_env, .. } => secret_env,
        Transport::Http { secret_headers, .. } => secret_headers,
    };
    if names.is_empty() {
        return Some(NO_CREDENTIALS.to_owned());
    }
    let names = names.clone();
    let server = spec.name.clone();
    tokio::task::spawn_blocking(move || {
        let mut records = CredentialRecords::default();
        for name in names {
            records.read(secrets.as_ref(), &server, &name).ok()?;
        }
        records.revision()
    })
    .await
    .ok()
    .flatten()
}

/// The protocol version the gateway asks servers for.
///
/// The newest version with an `initialize` handshake, which every current server either
/// speaks or answers with its own older version. rmcp's client accepts whatever version the
/// server answers, so older and newer servers both connect.
pub(crate) const UPSTREAM_PROTOCOL: ProtocolVersion = ProtocolVersion::LATEST_WITH_INITIALIZE;

/// The client half the gateway runs against one server. Relays what the server sends back
/// (progress, list changes) to the slot that owns the connection.
pub(crate) struct UpstreamClient {
    slot: Weak<Slot>,
    info: ClientConfig,
}

impl UpstreamClient {
    pub(crate) fn new(slot: Weak<Slot>) -> Self {
        let info = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("navak-gateway", env!("CARGO_PKG_VERSION")),
        )
        .with_protocol_version(UPSTREAM_PROTOCOL);
        Self { slot, info }
    }
}

impl ClientHandler for UpstreamClient {
    fn get_info(&self) -> ClientConfig {
        self.info.clone()
    }

    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        if let Some(slot) = self.slot.upgrade() {
            slot.relay_progress(params).await;
        }
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(slot) = self.slot.upgrade() {
            slot.spawn_catalog_refresh();
        }
    }

    async fn on_resource_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(slot) = self.slot.upgrade() {
            slot.spawn_catalog_refresh();
        }
    }

    async fn on_prompt_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(slot) = self.slot.upgrade() {
            slot.spawn_catalog_refresh();
        }
    }
}

/// The child process of a stdio server and the job that holds its whole tree.
struct ChildProcess {
    child: Child,
    pid: u32,
    job: Arc<Job>,
    stderr: JoinHandle<()>,
}

/// A connected server.
pub(crate) struct Upstream {
    service: RunningService<RoleClient, UpstreamClient>,
    process: Option<ChildProcess>,
    pub(crate) credential_revision: Option<String>,
    pub(crate) oauth_generation: Option<uuid::Uuid>,
}

impl Upstream {
    #[cfg(test)]
    pub(crate) async fn from_test_io(
        client: UpstreamClient,
        io: tokio::io::DuplexStream,
    ) -> std::result::Result<Self, Box<ClientInitializeError>> {
        let service = client.serve(tokio::io::split(io)).await.map_err(Box::new)?;
        Ok(Self {
            service,
            process: None,
            credential_revision: Some(NO_CREDENTIALS.to_owned()),
            oauth_generation: None,
        })
    }

    /// Starts or connects to the server described by `spec` and completes the handshake.
    pub(crate) async fn start(
        spec: &ServerSpec,
        secrets: &dyn SecretSource,
        client: UpstreamClient,
        oauth: Option<oauth::OAuthHttp>,
    ) -> Result<Self> {
        if spec.oauth && !matches!(spec.transport, Transport::Http { .. }) {
            return Err(oauth::unavailable(spec));
        }
        // Covers the handshake only; `npx` may first download its package.
        let connect_timeout = Duration::from_secs(spec.start_timeout_seconds.max(1));
        let mut records = CredentialRecords::default();
        match &spec.transport {
            Transport::Stdio {
                command,
                args,
                cwd,
                env,
                secret_env,
            } => {
                let mut cmd = Command::from(navak_win::spawn::command(resolve_program(command)));
                cmd.args(args)
                    .envs(env)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    // No console window, and suspended until it is in its job: with `npx` the
                    // direct child is `cmd.exe`, which starts `node` within milliseconds and
                    // would escape the job if it ran before the assignment.
                    .creation_flags(navak_win::spawn::no_window_flags(CREATE_SUSPENDED))
                    .kill_on_drop(true);
                if let Some(cwd) = cwd {
                    cmd.current_dir(cwd);
                }
                for name in secret_env {
                    // Secrets go into the child's environment only: never argv, never logs.
                    let value = records.read(secrets, &spec.name, name)?;
                    cmd.env(name, text(&value, &spec.name, name)?);
                }
                let (process, stdout, stdin) = spawn_contained(&spec.name, command, &mut cmd)?;
                let connect = client.serve((stdout, stdin));
                match tokio::time::timeout(connect_timeout, connect).await {
                    Ok(Ok(service)) => Ok(Self {
                        service,
                        process: Some(process),
                        credential_revision: records.revision(),
                        oauth_generation: None,
                    }),
                    Ok(Err(err)) => {
                        process.kill().await;
                        Err(Error::Connect {
                            server: spec.name.clone(),
                            message: handshake_error_text(&err),
                        })
                    }
                    Err(_) => {
                        process.kill().await;
                        Err(Error::ConnectTimeout(spec.name.clone()))
                    }
                }
            }
            Transport::Http {
                url,
                headers,
                secret_headers,
            } => {
                crate::tls::ensure_provider();
                let mut custom = HashMap::new();
                for (name, value) in headers {
                    custom.insert(header_name(name)?, header_value(name, value, false)?);
                }
                for name in secret_headers {
                    let value = records.read(secrets, &spec.name, name)?;
                    let value = text(&value, &spec.name, name)?;
                    custom.insert(header_name(name)?, header_value(name, value, true)?);
                }
                let mut config = StreamableHttpClientTransportConfig::with_uri(url.as_str());
                config.custom_headers = custom;
                let connection = if spec.oauth {
                    let http = oauth.ok_or_else(|| oauth::unavailable(spec))?;
                    if !http.matches(spec) {
                        return Err(oauth::unavailable(spec));
                    }
                    let revision = http.revision();
                    let transport = http.transport(config);
                    (
                        tokio::time::timeout(connect_timeout, client.serve(transport)).await,
                        Some(revision),
                    )
                } else {
                    if oauth.is_some() {
                        return Err(oauth::unavailable(spec));
                    }
                    let transport = StreamableHttpClientTransport::from_config(config);
                    (
                        tokio::time::timeout(connect_timeout, client.serve(transport)).await,
                        None,
                    )
                };
                match connection.0 {
                    Ok(Ok(service)) => Ok(Self {
                        service,
                        process: None,
                        credential_revision: oauth::revision(records.revision(), connection.1),
                        oauth_generation: connection.1,
                    }),
                    Ok(Err(err)) => Err(Error::Connect {
                        server: spec.name.clone(),
                        message: handshake_error_text(&err),
                    }),
                    Err(_) => Err(Error::ConnectTimeout(spec.name.clone())),
                }
            }
        }
    }

    /// A handle for sending requests; cheap to clone.
    pub(crate) fn peer(&self) -> Peer<RoleClient> {
        self.service.peer().clone()
    }

    /// Process id of the child, for a stdio server.
    pub(crate) fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(|process| process.pid)
    }

    /// Whether the connection is gone (the child exited or the HTTP session broke).
    pub(crate) fn is_closed(&mut self) -> bool {
        if self.service.is_closed() || self.service.peer().is_transport_closed() {
            return true;
        }
        self.process
            .as_mut()
            .is_some_and(|process| !matches!(process.child.try_wait(), Ok(None)))
    }

    /// Closes the connection and makes sure no process of the server is left.
    pub(crate) async fn stop(self) {
        let Self {
            mut service,
            process,
            ..
        } = self;
        // Closing the transport closes the child's stdin, which is how stdio servers expect
        // to be told to exit.
        let _ = service.close_with_timeout(GRACEFUL_EXIT).await;
        if let Some(mut process) = process {
            let _ = tokio::time::timeout(GRACEFUL_EXIT, process.child.wait()).await;
            process.kill().await;
        }
    }
}

impl ChildProcess {
    /// Kills the whole tree and waits until the direct child is gone.
    async fn kill(mut self) {
        // The job reaches grandchildren the direct child started (npx -> node).
        if let Err(err) = self.job.terminate(1) {
            tracing::warn!(pid = self.pid, "could not terminate the job: {err}");
            let _ = self.child.start_kill();
        }
        let _ = tokio::time::timeout(KILL_WAIT, self.child.wait()).await;
        self.stderr.abort();
        // Dropping the job closes it; being kill-on-close, that ends anything still inside.
        drop(self.job);
    }
}

type Pipes = (
    ChildProcess,
    tokio::process::ChildStdout,
    tokio::process::ChildStdin,
);

/// Spawns `cmd` suspended, puts it into a fresh job and only then lets it run.
fn spawn_contained(server: &ServerName, program: &str, cmd: &mut Command) -> Result<Pipes> {
    let spawn_error = |source| Error::Spawn {
        program: program.to_owned(),
        source,
    };
    // Created first so a failure here starts nothing, and listed as an agent's before the
    // server runs: it is third-party code an agent's calls drive.
    let job = new_agent_job(None).map_err(Error::Job)?;
    let mut child = cmd.spawn().map_err(spawn_error)?;
    // The unreaped child holds its process handle, so the PID cannot be recycled before the
    // assignment below.
    let pid = child
        .id()
        .ok_or_else(|| spawn_error(std::io::Error::other("process exited at once")))?;
    if let Err(err) = job.assign_pid(pid) {
        let _ = child.start_kill();
        return Err(Error::Job(err));
    }
    if let Err(err) = resume_process(pid) {
        let _ = job.terminate(1);
        return Err(spawn_error(std::io::Error::other(format!(
            "could not resume the suspended process: {err}"
        ))));
    }
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = job.terminate(1);
        return Err(spawn_error(std::io::Error::other("stdio was not piped")));
    };
    let stderr = tokio::spawn(log_stderr(server.clone(), stderr));
    Ok((
        ChildProcess {
            child,
            pid,
            job,
            stderr,
        },
        stdout,
        stdin,
    ))
}

/// Drains stderr so a full pipe cannot stall the server.
async fn log_stderr(server: ServerName, mut stderr: impl AsyncRead + Unpin) {
    let mut buffer = [0; STDERR_BUFFER_BYTES];
    if let Ok(1..) = stderr.read(&mut buffer).await {
        // Server output may contain secrets or call arguments.
        tracing::debug!(%server, "the server wrote to stderr");
        while let Ok(1..) = stderr.read(&mut buffer).await {}
    }
}

fn header_name(name: &str) -> Result<HeaderName> {
    HeaderName::from_bytes(name.as_bytes()).map_err(|_| Error::InvalidHeader(name.to_owned()))
}

/// Transport and handshake errors can carry the upstream message or raw HTTP body.
fn handshake_error_text(err: &ClientInitializeError) -> String {
    match err {
        ClientInitializeError::JsonRpcError(err) => format!("JSON-RPC error {}", err.code.0),
        ClientInitializeError::ConnectionClosed(_) => "the connection closed".into(),
        ClientInitializeError::TransportError { error, .. } => match http_status(error) {
            Some(status) => format!("handshake failed with HTTP {status}"),
            None => "handshake transport failure".into(),
        },
        ClientInitializeError::NoCompatibleProtocolVersion { .. } => {
            "no compatible protocol version".into()
        }
        ClientInitializeError::Cancelled => "handshake cancelled".into(),
        _ => "invalid handshake response".into(),
    }
}

/// The HTTP status code behind a transport error, if there is one, and nothing else of it:
/// bodies, headers and URLs stay out of diagnostics.
fn http_status(error: &(dyn std::error::Error + 'static)) -> Option<u16> {
    let mut current = Some(error);
    while let Some(error) = current {
        if error.is::<AuthRequiredError>() {
            return Some(401);
        }
        if error.is::<InsufficientScopeError>() {
            return Some(403);
        }
        current = error.source();
    }
    // rmcp keeps other statuses only in its error text, as `HTTP <code>` ahead of any body.
    status_in_text(&error.to_string())
}

fn status_in_text(text: &str) -> Option<u16> {
    let (_, rest) = text.split_once("HTTP ")?;
    let digits = rest.get(..3)?;
    let after = rest[3..].chars().next();
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) || after.is_some_and(char::is_alphanumeric)
    {
        return None;
    }
    digits.parse().ok().filter(|code| (100..600).contains(code))
}

/// A description safe to retain in gateway diagnostics.
pub(crate) fn service_error_text(err: &rmcp::ServiceError) -> String {
    match err {
        rmcp::ServiceError::McpError(err) => format!("JSON-RPC error {}", err.code.0),
        rmcp::ServiceError::TransportSend(_) => "could not send the request".into(),
        rmcp::ServiceError::TransportClosed => "the connection closed".into(),
        rmcp::ServiceError::UnexpectedResponse => "unexpected response".into(),
        rmcp::ServiceError::Cancelled { .. } => "cancelled".into(),
        rmcp::ServiceError::Timeout { .. } => "timeout".into(),
        rmcp::ServiceError::ListPaginationExceeded { max_pages } => {
            format!("listing exceeded {max_pages} pages")
        }
        _ => "transport failure".into(),
    }
}

fn header_value(name: &str, value: &str, secret: bool) -> Result<HeaderValue> {
    // The error names the header, never the value.
    let mut value =
        HeaderValue::from_str(value).map_err(|_| Error::InvalidHeader(name.to_owned()))?;
    value.set_sensitive(secret);
    Ok(value)
}

/// Shared ownership helper so slots can hand the client a back reference.
pub(crate) fn client_for(slot: &Arc<Slot>) -> UpstreamClient {
    UpstreamClient::new(Arc::downgrade(slot))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Write};
    use std::sync::Mutex;
    use tracing::instrument::WithSubscriber;

    #[tokio::test]
    async fn a_connection_keeps_the_revision_of_the_credentials_that_authenticated_it() {
        let server = ServerName::new("slack").unwrap();
        let spec = ServerSpec::new(
            server.clone(),
            Transport::Http {
                url: "http://127.0.0.1/mcp".into(),
                headers: Default::default(),
                secret_headers: vec!["Authorization".into(), "X-Workspace".into()],
            },
        );
        let store = Arc::new(crate::MemorySecrets::new());
        store.insert(server.clone(), "Authorization", "fixture-token");
        store.insert(server.clone(), "X-Workspace", "first-fixture");
        let mut records = CredentialRecords::default();
        // The actual transport reads the record and captures its revision in one call.
        let token = records
            .read(store.as_ref(), &server, "Authorization")
            .unwrap();
        let account = records
            .read(store.as_ref(), &server, "X-Workspace")
            .unwrap();
        let connection = records.revision().unwrap();
        assert_eq!(
            current_credential_revision(&spec, store.clone())
                .await
                .as_deref(),
            Some(connection.as_str())
        );
        assert!(!connection.contains(token.expose_str().unwrap()));

        // An unrelated change and a repeated write of the same fixture keep the binding.
        store.insert(server.clone(), "Unrelated", "other-fixture");
        store.insert(server.clone(), "X-Workspace", "first-fixture");
        assert_eq!(
            current_credential_revision(&spec, store.clone())
                .await
                .as_deref(),
            Some(connection.as_str())
        );
        store.insert(server.clone(), "X-Workspace", "second-fixture");
        assert_eq!(account.expose_str(), Some("first-fixture"));
        let changed = current_credential_revision(&spec, store.clone())
            .await
            .unwrap();
        assert_ne!(changed, connection);
        store.insert(server, "X-Workspace", "first-fixture");
        assert_ne!(
            current_credential_revision(&spec, store).await.unwrap(),
            connection
        );
    }

    #[tokio::test]
    async fn absent_and_unversioned_secrets_leave_a_server_unpinnable() {
        struct Legacy;
        impl SecretSource for Legacy {
            fn get(
                &self,
                _: &ServerName,
                _: &str,
            ) -> std::result::Result<Option<Secret>, crate::SecretError> {
                Ok(Some(Secret::from("legacy-fixture".to_owned())))
            }
        }

        let server = ServerName::new("local").unwrap();
        let spec = ServerSpec::new(
            server.clone(),
            Transport::Stdio {
                command: "unused".into(),
                args: Vec::new(),
                cwd: None,
                env: Default::default(),
                secret_env: vec!["TOKEN".into()],
            },
        );
        let mut connection = CredentialRecords::default();
        assert!(connection.read(&Legacy, &server, "TOKEN").is_ok());
        assert!(connection.revision().is_none());
        assert!(
            current_credential_revision(&spec, Arc::new(Legacy))
                .await
                .is_none()
        );
        assert!(
            current_credential_revision(&spec, Arc::new(crate::NoSecrets))
                .await
                .is_none()
        );
        let mut no_secrets = spec;
        if let Transport::Stdio { secret_env, .. } = &mut no_secrets.transport {
            secret_env.clear();
        }
        assert_eq!(
            current_credential_revision(&no_secrets, Arc::new(Legacy))
                .await
                .as_deref(),
            Some(NO_CREDENTIALS)
        );
    }

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Log {
        fn subscriber(&self) -> impl tracing::Subscriber + use<> {
            let writer = self.clone();
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(move || writer.clone())
                .finish()
        }

        fn contains(&self, text: &str) -> bool {
            String::from_utf8_lossy(&self.0.lock().unwrap()).contains(text)
        }
    }

    /// An HTTP endpoint answering every request with `status` and a body that must not leak.
    async fn failing_endpoint(status: &'static str, headers: &'static str) -> String {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/mcp?key=query-marker",
            listener.local_addr().unwrap()
        );
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buffer = [0; 4096];
                    let _ = socket.read(&mut buffer).await;
                    let body = "body-marker";
                    let response = format!(
                        "HTTP/1.1 {status}\r\n{headers}Content-Type: text/plain\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        url
    }

    #[tokio::test]
    async fn a_failed_http_handshake_names_the_status_code_only() {
        let cases = [
            ("401 Unauthorized", "", "401"),
            (
                "401 Unauthorized",
                "WWW-Authenticate: Bearer realm=\"header-marker\"\r\n",
                "401",
            ),
            ("403 Forbidden", "", "403"),
            ("404 Not Found", "", "404"),
            ("503 Service Unavailable", "", "503"),
        ];
        for (status, headers, code) in cases {
            let url = failing_endpoint(status, headers).await;
            let spec = ServerSpec::new(
                ServerName::new("remote").unwrap(),
                Transport::Http {
                    url,
                    headers: Default::default(),
                    secret_headers: Vec::new(),
                },
            );
            let result = Upstream::start(
                &spec,
                &crate::secret::NoSecrets,
                UpstreamClient::new(Weak::new()),
                None,
            )
            .await;
            let Err(Error::Connect { message, .. }) = result else {
                panic!("expected a handshake failure for {status}");
            };
            assert!(
                message.contains(&format!("HTTP {code}")),
                "{status}: the status code is missing from {message:?}"
            );
            for marker in ["body-marker", "query-marker", "header-marker"] {
                assert!(!message.contains(marker), "{status}: {message:?} leaks");
            }
        }
    }

    #[tokio::test]
    async fn stderr_diagnostic_does_not_include_server_output() {
        const MARKER: &str = "stderr-test-marker";
        let logs = Log::default();
        let server = ServerName::new("noisy").unwrap();
        let input = format!("{MARKER}\n");
        log_stderr(server, input.as_bytes())
            .with_subscriber(logs.subscriber())
            .await;
        assert!(logs.contains("noisy"), "the stderr diagnostic was absent");
        assert!(!logs.contains(MARKER), "stderr contents reached the log");
    }

    #[tokio::test]
    async fn stderr_drains_unterminated_output_in_bounded_chunks() {
        const OUTPUT_BYTES: usize = 1024 * 1024;

        struct UnterminatedStderr<'a> {
            logs: &'a Log,
            remaining: usize,
            largest_read: usize,
        }

        impl AsyncRead for UnterminatedStderr<'_> {
            fn poll_read(
                mut self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<io::Result<()>> {
                if self.remaining != OUTPUT_BYTES {
                    assert!(
                        self.logs.contains("noisy"),
                        "the drainer kept reading an unterminated line before processing its first chunk"
                    );
                }
                self.largest_read = self.largest_read.max(buf.remaining());
                let size = self.remaining.min(buf.remaining());
                buf.initialize_unfilled_to(size).fill(0xff);
                buf.advance(size);
                self.remaining -= size;
                std::task::Poll::Ready(Ok(()))
            }
        }

        let logs = Log::default();
        let mut input = UnterminatedStderr {
            logs: &logs,
            remaining: OUTPUT_BYTES,
            largest_read: 0,
        };
        log_stderr(ServerName::new("noisy").unwrap(), &mut input)
            .with_subscriber(logs.subscriber())
            .await;
        assert_eq!(input.remaining, 0);
        assert!(
            input.largest_read <= 1000,
            "stderr read exceeded its byte budget"
        );
    }
}

//! One verified archive per private child. Private storage is mediated by the engine.
use super::*;
mod http;
mod http_transport;
#[cfg(test)]
mod installed_http;
mod proposal;
mod session_feed;
mod session_send;
mod storage;
use navak_plugins::{PanelLimits, PanelTree};
use serde_json::{Value, json};
use session_feed::SessionChannel;
use std::{io, process::Stdio, time::Duration};
use storage::StorageChannel;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

const REQUEST_BYTES: usize = 32 * 1024;
const RESPONSE_BYTES: usize = 512 * 1024;
const HOST_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Ready,
    GuestFailed,
    FeedBuffered,
    HttpBuffered,
    HttpFetch {
        url: String,
    },
    OutboxPropose {
        request: navak_plugins::outbox_propose::Proposal,
    },
    ReadSession {
        session: String,
    },
    SendToSession {
        session: String,
        text: String,
    },
    Storage {
        call: navak_plugins::StorageCall,
    },
    Commands {
        commands: Vec<navak_plugins::CommandDecl>,
    },
    Panel {
        panel: PanelTree,
    },
    CommandFinished,
    Closed,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

async fn write_frame(
    w: &mut (impl AsyncWrite + Unpin),
    bytes: &[u8],
    max: usize,
) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > max {
        return Err(invalid());
    }
    w.write_u32_le(u32::try_from(bytes.len()).map_err(|_| invalid())?)
        .await?;
    w.write_all(bytes).await?;
    w.flush().await
}

async fn read_reply(r: &mut (impl AsyncRead + Unpin)) -> io::Result<Reply> {
    let len = r.read_u32_le().await? as usize;
    if !(1..=RESPONSE_BYTES).contains(&len) {
        return Err(invalid());
    }
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

enum HostError {
    Guest,
    Request(RpcError),
}

impl From<io::Error> for HostError {
    fn from(_: io::Error) -> Self {
        Self::Request(unavailable())
    }
}

impl From<RpcError> for HostError {
    fn from(error: RpcError) -> Self {
        Self::Request(error)
    }
}

async fn guest_reply(r: &mut (impl AsyncRead + Unpin)) -> Result<Reply, HostError> {
    match read_reply(r).await? {
        Reply::GuestFailed => Err(HostError::Guest),
        reply => Ok(reply),
    }
}

// Field order matters: terminate the job before releasing its private working directory.
struct Host {
    child: tokio::process::Child,
    _job: navak_win::Job,
    _home: tempfile::TempDir,
}

fn spawn_host() -> io::Result<Host> {
    let exe = std::env::current_exe()?.with_file_name("navak-plugin-host.exe");
    let home = tempfile::tempdir()?;
    let mut command = navak_win::spawn::command(exe);
    command.env_clear().current_dir(home.path());
    for key in ["SystemRoot", "WINDIR", "SystemDrive"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        command.env(key, home.path());
    }
    let job = navak_win::Job::new().map_err(io::Error::other)?;
    let child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    job.assign_pid(child.id().ok_or_else(invalid)?)
        .map_err(io::Error::other)?;
    Ok(Host {
        child,
        _job: job,
        _home: home,
    })
}

pub(super) enum Operation {
    ListPanels,
    Render(String),
    ListCommands,
    Run(String),
}

pub(super) struct Caller {
    pub(super) owner: navak_ipc::ConnectionContext,
    pub(super) session: Option<navak_core::model::SessionId>,
}

struct ActiveHost {
    // Invalidate queued storage work before releasing the process and its pipes.
    storage: Option<StorageChannel>,
    host: Host,
    input: tokio::process::ChildStdin,
    output: tokio::process::ChildStdout,
    commands: Vec<navak_plugins::CommandDecl>,
}

impl ActiveHost {
    async fn open(
        mut host: Host,
        permit: tokio::sync::SemaphorePermit<'_>,
        header: Value,
        bytes: &[u8],
        storage: Option<StorageChannel>,
    ) -> Result<Self, HostError> {
        let mut input = host.child.stdin.take().ok_or_else(invalid)?;
        let mut output = host.child.stdout.take().ok_or_else(invalid)?;
        write_frame(
            &mut input,
            &serde_json::to_vec(&header).map_err(io::Error::from)?,
            REQUEST_BYTES,
        )
        .await?;
        write_frame(
            &mut input,
            bytes,
            PackageLimits::default().max_package_bytes as usize,
        )
        .await?;
        drop(permit);
        if !matches!(
            storage::receive(&mut input, &mut output, storage.as_ref(), None, None).await?,
            Reply::Ready
        ) {
            return Err(invalid().into());
        }
        write_frame(&mut input, br#"{"action":"activate"}"#, REQUEST_BYTES).await?;
        let Reply::Commands { commands } =
            storage::receive(&mut input, &mut output, storage.as_ref(), None, None).await?
        else {
            return Err(invalid().into());
        };
        Ok(Self {
            host,
            input,
            output,
            commands,
            storage,
        })
    }
    async fn receive(
        &mut self,
        feed: Option<&SessionChannel>,
        http: Option<&http::HttpCall>,
    ) -> Result<Reply, HostError> {
        storage::receive(
            &mut self.input,
            &mut self.output,
            self.storage.as_ref(),
            feed,
            http,
        )
        .await
    }
    async fn call(
        &mut self,
        request: Value,
        feed: Option<&SessionChannel>,
        http: Option<&http::HttpCall>,
    ) -> Result<Reply, HostError> {
        self.send(request).await?;
        self.receive(feed, http).await
    }
    async fn send(&mut self, request: Value) -> io::Result<()> {
        write_frame(
            &mut self.input,
            &serde_json::to_vec(&request)?,
            REQUEST_BYTES,
        )
        .await
    }
    async fn close(mut self) -> io::Result<()> {
        write_frame(&mut self.input, br#"{"action":"close"}"#, REQUEST_BYTES).await?;
        drop(self.input);
        if !matches!(read_reply(&mut self.output).await?, Reply::Closed)
            || self.output.read(&mut [0u8; 1]).await? != 0
            || !self.host.child.wait().await?.success()
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl Plugins {
    async fn command_reply(
        &self,
        response: impl std::future::Future<Output = Result<Reply, HostError>>,
        id: &str,
        review: &str,
    ) -> Result<Reply, HostError> {
        let revoked = async {
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                self.panel_grant(id, review).await?;
            }
        };
        tokio::select! {
            reply = response => reply,
            result = revoked => result,
        }
    }

    async fn record_guest_failure(
        &self,
        id: String,
        review: String,
        slot: Arc<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<(), RpcError> {
        // Once the host confirms a failure, finish accounting even if the IPC client leaves.
        let service = self.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let _permit = service.worker.acquire().await.map_err(|_| unavailable())?;
            let (current, _) = service.panel_grant(&id, &review).await?;
            if !service
                .store
                .call(move |db| db.record_plugin_failure(&id, &current.revision))
                .await
                .map_err(|_| unavailable())?
            {
                return Err(stale());
            }
            Ok(())
        })
        .await
        .map_err(|_| unavailable())?
    }

    async fn panel_grant(
        &self,
        id: &str,
        review: &str,
    ) -> Result<(StoredPlugin, PluginRecord), RpcError> {
        let row = self.existing(id.to_owned()).await?.ok_or_else(stale)?;
        let record = record(&row)?;
        if receipt(&row.digest, Some(&row.revision)) != review
            || !record.enabled
            || record.id != id
            || !record.requested.supported_by_installed_host()
            || record.granted != record.requested
            || !record.trusted_by(&self.current_trust().await?)
        {
            return Err(stale());
        }
        Ok((row, record))
    }

    pub(super) async fn host_request(
        &self,
        id: String,
        review: String,
        operation: Operation,
    ) -> Result<PluginResult, RpcError> {
        self.host_request_for(id, review, operation, None).await
    }

    pub(super) async fn host_request_for(
        &self,
        id: String,
        review: String,
        operation: Operation,
        caller: Option<Caller>,
    ) -> Result<PluginResult, RpcError> {
        if id.len() > 64
            || review.len() != 64
            || matches!(&operation, Operation::Render(local) | Operation::Run(local) if local.len() > 128)
        {
            return Err(RpcError::bad_request("invalid installed plugin request"));
        }
        let slot = Arc::new(
            self.panels
                .clone()
                .try_acquire_owned()
                .map_err(|_| unavailable())?,
        );
        let (row, grant) = self.panel_grant(&id, &review).await?;
        let key = id.clone();
        let rev = row.revision.clone();
        let reading = slot.clone();
        let bytes = self
            .store
            .call(move |db| {
                let _slot = reading;
                db.plugin_archive_bounded(&key, &rev, PackageLimits::default().max_package_bytes)
            })
            .await
            .map_err(|_| unavailable())?
            .ok_or_else(stale)?;
        let config = self.config.clone();

        let verifying = slot.clone();
        let expected_digest = row.digest.clone();
        let (checked, grant) = tokio::task::spawn_blocking(move || {
            let _slot = verifying;
            let checked = verify(&config, bytes)?;
            let manifest = checked.package.manifest();
            if checked.digest != expected_digest
                || !manifest.permissions.supported_by_installed_host()
                || PluginRecord::after_install(Some(&grant), &checked.package)
                    .as_ref()
                    .ok()
                    != Some(&grant)
            {
                return Err(stale());
            }
            Ok((checked, grant))
        })
        .await
        .map_err(|_| unavailable())??;
        let manifest = checked.package.manifest();
        if matches!(operation, Operation::ListPanels) {
            let _permit = self.worker.acquire().await.map_err(|_| unavailable())?;
            let (current, record) = self.panel_grant(&id, &review).await?;
            let mut plugin = view(&record, current.digest, Some(&current.revision), true, true);
            let generation = self.masking.known().generation();
            plugin.panels = manifest
                .panels
                .iter()
                .filter(|p| self.masking.outbound(&p.id).1 == 0)
                .map(|p| (p.id.clone(), self.masking.outbound(&p.title).0))
                .collect();
            return deliver(&self.masking, generation, PluginResult::Package { plugin });
        };
        if matches!(&operation, Operation::Render(p) if !manifest.has_panel(p))
            || matches!(&operation, Operation::Run(c) if !manifest.has_command(c))
        {
            return Err(stale());
        }
        let storage = if grant.granted.storage {
            Some(
                StorageChannel::open(self, &id, row.revision.clone(), &review, Arc::clone(&slot))
                    .await?,
            )
        } else {
            None
        };
        let selected = caller
            .as_ref()
            .and_then(|c| c.session.as_ref().map(|s| (s, &c.owner)));
        if selected.is_some()
            && !grant.granted.read_session
            && !grant.granted.send_to_session
            && !grant.granted.outbox_propose
        {
            return Err(RpcError::bad_request(
                "the plugin has no session permission",
            ));
        }
        let state = selected.map_or_else(
            || "{}".to_owned(),
            |(session, _)| json!({"session":session.as_str()}).to_string(),
        );
        let write_target = if let Some((session, _)) = selected
            && (grant.granted.send_to_session || grant.granted.outbox_propose)
            && matches!(operation, Operation::Run(_))
        {
            Some(session_send::Target::prepare(self, session.clone()).await?)
        } else {
            None
        };
        let call_timeout = navak_plugins::RuntimeLimits::for_manifest(manifest).call_timeout;
        let deadline = std::time::Instant::now() + HOST_DEADLINE;
        let mut feed = selected.map(|(session, owner)| SessionChannel {
            owner: owner.clone(),
            service: self.clone(),
            package: id.clone(),
            review: review.clone(),
            session: session.clone(),
            write_call: None,
            pin: Arc::clone(&slot),
            deadline,
        });
        let version = grant.granted.installed_host_version().ok_or_else(stale)?;
        let http = caller
            .filter(|_| !grant.granted.http_hosts.is_empty())
            .map(|caller| {
                Arc::new(http::Authority::new(
                    self.clone(),
                    row,
                    grant.clone(),
                    caller.owner,
                    slot.clone(),
                ))
            });
        let header = json!({"version":version,"id":grant.id,"digest":checked.digest,
            "publisher":{"id":grant.publisher,"public_key":grant.signing_key}});
        let bytes = checked.bytes;
        let response = tokio::time::timeout(HOST_DEADLINE, async {
            // Serialize only the handoff with install/disable. While the guest runs,
            // management stays responsive and may invalidate its eventual reply.
            let permit = self.worker.acquire().await.map_err(|_| unavailable())?;
            self.panel_grant(&id, &review).await?;
            let host = spawn_host().map_err(|_| unavailable())?;
            tracing::debug!("started installed panel host");
            let mut host = ActiveHost::open(host, permit, header, &bytes, storage).await?;
            let response = match &operation {
                Operation::Render(panel) => {
                    let call =
                        http::HttpCall::for_action(http.as_ref(), &host, call_timeout, deadline)?;
                    host.call(
                        json!({"action":"render_panel","panel":panel,"state":state}),
                        feed.as_ref(),
                        call.as_ref(),
                    )
                    .await?
                }
                Operation::ListCommands => Reply::Commands {
                    commands: std::mem::take(&mut host.commands),
                },
                Operation::Run(command) => {
                    if !host.commands.iter().any(|item| item.id == *command) {
                        return Err(stale().into());
                    }
                    // Serialize the handoff, but allow disable/install while the guest runs.
                    let permit = self.worker.acquire().await.map_err(|_| unavailable())?;
                    self.panel_grant(&id, &review).await?;
                    let request = if feed.is_some() {
                        json!({"action":"run_command","command":command,"args":state})
                    } else {
                        json!({"action":"run_command","command":command})
                    };
                    if let (Some(channel), Some(target)) = (feed.as_mut(), write_target) {
                        let pid = host.host.child.id().ok_or_else(unavailable)?;
                        channel.write_call = Some(session_send::WriteCall::start(
                            target,
                            pid,
                            call_timeout,
                            channel.deadline,
                        )?);
                    }
                    let call =
                        http::HttpCall::for_action(http.as_ref(), &host, call_timeout, deadline)?;
                    host.send(request).await.map_err(|_| unavailable())?;
                    drop(permit);
                    self.command_reply(host.receive(feed.as_ref(), call.as_ref()), &id, &review)
                        .await?
                }
                Operation::ListPanels => unreachable!(),
            };
            host.close().await.map_err(|_| unavailable())?;
            Ok(response)
        })
        .await
        .map_err(|_| unavailable())?;
        let response = match response {
            Ok(reply) => reply,
            Err(HostError::Request(error)) => return Err(error),
            Err(HostError::Guest) => {
                self.record_guest_failure(id, review, slot).await?;
                return Err(unavailable());
            }
        };
        let masking = self.masking.clone();
        let mask_generation = masking.known().generation();
        let masking_slot = slot.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _slot = masking_slot;
            match (operation, response) {
                (Operation::Render(_), Reply::Panel { panel }) => Ok(PluginResult::Panel {
                    panel: masked(panel, &masking)?,
                }),
                (Operation::ListCommands, Reply::Commands { commands }) => {
                    Ok(PluginResult::Commands {
                        commands: commands
                            .into_iter()
                            .filter(|c| masking.outbound(&c.id).1 == 0)
                            .map(|c| (c.id, masking.outbound(&c.title).0))
                            .collect(),
                    })
                }
                (Operation::Run(_), Reply::CommandFinished) => Ok(PluginResult::CommandFinished),
                _ => Err(unavailable()),
            }
        })
        .await
        .map_err(|_| unavailable())??;
        let _permit = self.worker.acquire().await.map_err(|_| unavailable())?;
        self.panel_grant(&id, &review).await?;
        deliver(&self.masking, mask_generation, result)
    }
}

// Commit the prepared reply only while the mask set used to prepare it is current.
fn deliver(
    masking: &crate::secrets::Masking,
    generation: u64,
    reply: PluginResult,
) -> Result<PluginResult, RpcError> {
    masking
        .known()
        .at_generation(generation, |_| reply)
        .ok_or_else(stale)
}

// Mask every guest-controlled string, including action ids and opaque button data. Reject
// a changed identifier if it would leave the resulting tree invalid.
fn masked(mut tree: PanelTree, masking: &crate::secrets::Masking) -> Result<Value, RpcError> {
    use navak_plugins::Node;
    tree.validate(&PanelLimits::PANEL)
        .map_err(|_| unavailable())?;
    let mut pending = vec![&mut tree.root];
    let mask = |s: &mut String| *s = masking.outbound(s).0;
    while let Some(node) = pending.pop() {
        match node {
            Node::Text { text } | Node::Heading { text } => mask(text),
            Node::List { children } | Node::Row { children } => pending.extend(children),
            Node::Button {
                action,
                label,
                payload,
            } => {
                mask(action);
                mask(label);
                mask(payload);
            }
            Node::Field(field) => {
                mask(&mut field.id);
                mask(&mut field.label);
                mask(&mut field.value);
                if let Some(s) = &mut field.placeholder {
                    mask(s);
                }
            }
            Node::Divider => {}
        }
    }
    tree.validate(&PanelLimits::PANEL)
        .map_err(|_| unavailable())?;
    serde_json::to_value(tree).map_err(|_| unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn a_confirmed_failure_survives_client_disconnect() {
        use crate::plugins::tests::{package, target};
        let dir = tempfile::tempdir().unwrap();
        let key = navak_update::testing::TestKey::generate().unwrap();
        let source = dir.path().join("hello.navakplugin");
        std::fs::write(
            dir.path().join("plugins.toml"),
            format!(
                "[[publishers]]\nid='navak-example'\npublic_key='{}'",
                key.public_base64()
            ),
        )
        .unwrap();
        std::fs::write(
            &source,
            package(
                &key,
                include_bytes!("../../../../examples/plugins/hello/plugin.toml"),
                b"\0asm\x0d\0\x01\0",
            ),
        )
        .unwrap();
        let service = Plugins::new(
            Store::open(dir.path().join("engine.db")).unwrap(),
            dir.path(),
            crate::secrets::Masking::detached(),
        );
        let path = source.to_str().unwrap().to_owned();
        let inspected = target(&service, PluginRequest::Inspect { path: path.clone() }).await;
        let installed = target(
            &service,
            PluginRequest::Install {
                path,
                review: inspected.review,
            },
        )
        .await;
        let enabled = target(
            &service,
            PluginRequest::SetEnabled {
                id: "hello".into(),
                review: installed.review,
                enabled: true,
            },
        )
        .await;
        for _ in 0..2 {
            let slot = Arc::new(service.panels.clone().acquire_owned().await.unwrap());
            service
                .record_guest_failure("hello".into(), enabled.review.clone(), slot)
                .await
                .unwrap();
        }
        let worker = service.worker.acquire().await.unwrap();
        let slot = Arc::new(service.panels.clone().acquire_owned().await.unwrap());
        let mut pending =
            Box::pin(service.record_guest_failure("hello".into(), enabled.review, slot));
        tokio::select! {
            biased;
            result = &mut pending => panic!("worker is held: {result:?}"),
            () = std::future::ready(()) => {}
        }
        drop(pending);
        drop(worker);
        let _drained = service.panels.acquire().await.unwrap();
        let row = service.existing("hello".into()).await.unwrap().unwrap();
        assert!(
            !record(&row).unwrap().enabled,
            "third confirmed failure was lost"
        );
    }

    #[tokio::test]
    async fn disabling_a_signed_revision_interrupts_a_pending_command_reply() {
        use crate::plugins::tests::{package, target};
        let dir = tempfile::tempdir().unwrap();
        let key = navak_update::testing::TestKey::generate().unwrap();
        std::fs::write(
            dir.path().join("plugins.toml"),
            format!(
                "[[publishers]]\nid='navak-example'\npublic_key='{}'",
                key.public_base64()
            ),
        )
        .unwrap();
        let service = Plugins::new(
            Store::open(dir.path().join("engine.db")).unwrap(),
            dir.path(),
            crate::secrets::Masking::detached(),
        );
        let source = dir.path().join("hello.navakplugin");
        std::fs::write(
            &source,
            package(
                &key,
                include_bytes!("../../../../examples/plugins/hello/plugin.toml"),
                b"\0asm\x0d\0\x01\0",
            ),
        )
        .unwrap();
        let path = source.to_str().unwrap().to_owned();
        let inspected = target(&service, PluginRequest::Inspect { path: path.clone() }).await;
        let installed = target(
            &service,
            PluginRequest::Install {
                path,
                review: inspected.review,
            },
        )
        .await;
        let change = |review, enabled| PluginRequest::SetEnabled {
            id: "hello".into(),
            review,
            enabled,
        };
        let enabled = target(&service, change(installed.review, true)).await;
        let (mut output, _writer) = tokio::io::duplex(64);
        let waiting = service.command_reply(guest_reply(&mut output), "hello", &enabled.review);
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut waiting)
                .await
                .is_err()
        );
        target(&service, change(enabled.review.clone(), false)).await;
        assert!(
            matches!(tokio::time::timeout(Duration::from_secs(3), waiting).await,
            Ok(Err(HostError::Request(error))) if error.code == ErrorCode::Conflict)
        );
    }

    #[tokio::test]
    #[ignore = "requires the packaged host alongside the test executable"]
    async fn timeout_ends_a_host_waiting_for_the_rest_of_a_frame() {
        let mut host = spawn_host().unwrap();
        let process = navak_win::pipe_peer::PeerProcess::open(host.child.id().unwrap()).unwrap();
        let mut partial = host.child.stdin.take().unwrap();
        partial.write_all(&[1, 0]).await.unwrap();
        assert!(process.is_running().unwrap());
        let stuck = async move {
            host.child.wait().await.unwrap();
            drop(partial);
            drop(host);
        };
        assert!(
            tokio::time::timeout(Duration::from_millis(100), stuck)
                .await
                .is_err()
        );
        tokio::time::timeout(HOST_DEADLINE, async {
            while process.is_running().unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn panel_reply_masks_known_values_and_refuses_invalid_node_count() {
        let masking = crate::secrets::Masking::detached();
        masking.learn("synthetic-panel-marker");
        let mut tree = PanelTree {
            root: navak_plugins::Node::Text {
                text: "synthetic-panel-marker".into(),
            },
            node_count: 1,
        };
        assert!(
            !masked(tree.clone(), &masking)
                .unwrap()
                .to_string()
                .contains("synthetic-panel-marker")
        );
        tree.node_count = 10;
        assert!(masked(tree, &masking).is_err());
    }

    #[test]
    fn a_secret_learned_after_masking_invalidates_the_prepared_reply() {
        let masking = crate::secrets::Masking::detached();
        let generation = masking.known().generation();
        let panel = masked(
            PanelTree {
                node_count: 1,
                root: navak_plugins::Node::Text {
                    text: "late-fixture-secret".into(),
                },
            },
            &masking,
        )
        .unwrap();
        masking.learn("late-fixture-secret");
        assert_eq!(
            deliver(&masking, generation, PluginResult::Panel { panel })
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
    }

    #[tokio::test]
    async fn response_frames_reject_oversize_and_truncation() {
        for data in [
            u32::MAX.to_le_bytes().to_vec(),
            vec![2, 0, 0],
            vec![4, 0, 0, 0, 123],
        ] {
            assert!(read_reply(&mut data.as_slice()).await.is_err());
        }
    }
}

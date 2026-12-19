use super::session_feed::{CancelPublication, hold_publisher};
use super::session_send::command_is_live;
use super::*;
use navak_plugins::http_fetch::{
    FETCH_FRAME_BYTES, FetchAnswer, MAX_BODY_BYTES, MAX_URL_BYTES, permitted_url,
};
use navak_win::pipe_peer::PeerProcess;
use std::fs::File;
use std::io::Write as _;
use std::os::windows::io::AsHandle as _;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;
use tokio::sync::OwnedSemaphorePermit;

pub(super) struct Authority {
    service: Plugins,
    expected: StoredPlugin,
    grant: PluginRecord,
    owner: navak_ipc::ConnectionContext,
    _pin: Arc<OwnedSemaphorePermit>,
}

impl Authority {
    pub(super) fn new(
        service: Plugins,
        expected: StoredPlugin,
        grant: PluginRecord,
        owner: navak_ipc::ConnectionContext,
        pin: Arc<OwnedSemaphorePermit>,
    ) -> Self {
        Self {
            service,
            expected,
            grant,
            owner,
            _pin: pin,
        }
    }
}

#[derive(Clone)]
pub(super) struct HttpCall {
    authority: Arc<Authority>,
    peer: Arc<PeerProcess>,
    deadline: Instant,
}

impl HttpCall {
    pub(super) fn for_action(
        authority: Option<&Arc<Authority>>,
        host: &ActiveHost,
        timeout: Duration,
        outer_deadline: Instant,
    ) -> Result<Option<Self>, RpcError> {
        let Some(authority) = authority else {
            return Ok(None);
        };
        let pid = host.host.child.id().ok_or_else(unavailable)?;
        let peer = PeerProcess::open(pid).map_err(|_| unavailable())?;
        Ok(Some(Self {
            authority: Arc::clone(authority),
            peer: Arc::new(peer),
            deadline: outer_deadline.min(Instant::now() + timeout),
        }))
    }

    // The operation under the SQLite writer is a permission decision or the final pipe
    // byte. DNS, TLS and response reads happen outside these guards.
    async fn publish(
        &self,
        send: impl FnOnce() -> io::Result<()> + Send + 'static,
    ) -> Result<bool, HostError> {
        let lifetime = CancelPublication(Arc::new(Mutex::new(true)));
        let active = Arc::clone(&lifetime.0);
        let call = self.clone();
        let result = self
            .authority
            .service
            .store
            .call(move |db| {
                let a = &call.authority;
                let permitted = db.publish_plugin_output(&a.grant.id, &a.expected, None, || {
                    let Some(_publisher) = hold_publisher(&a.service.config, &a.grant) else {
                        return Ok(false);
                    };
                    let live = active.lock().unwrap_or_else(PoisonError::into_inner);
                    if !*live {
                        return Ok(false);
                    }
                    a.owner
                        .if_registered_owner(|| {
                            if !command_is_live(&call.peer, call.deadline) {
                                return Ok(false);
                            }
                            send()?;
                            Ok(true)
                        })
                        .unwrap_or(Ok(false))
                })?;
                Ok(permitted.unwrap_or(Ok::<bool, io::Error>(false)))
            })
            .await
            .map_err(|_| unavailable())??;
        Ok(result)
    }

    pub(super) async fn reply(
        &self,
        raw: &str,
        input: &mut tokio::process::ChildStdin,
        output: &mut tokio::process::ChildStdout,
    ) -> Result<(), HostError> {
        if raw.len() > MAX_URL_BYTES {
            return send_answer(input, &FetchAnswer::Limit).await;
        }
        let hosts = &self.authority.grant.granted.http_hosts;
        let Some(url) = permitted_url(raw, hosts) else {
            return send_answer(input, &FetchAnswer::Denied).await;
        };
        let answer = http_transport::fetch(url.as_str(), hosts, self.deadline, |host| async move {
            hosts.contains(&host) && self.publish(|| Ok(())).await.unwrap_or(false)
        })
        .await;
        let FetchAnswer::Body { text } = &answer else {
            return send_answer(input, &answer).await;
        };
        if text.len() > MAX_BODY_BYTES {
            return send_answer(input, &FetchAnswer::Limit).await;
        }
        send_answer(input, &answer).await?;
        input.write_u32_le(1).await?;
        input.flush().await?;
        if !matches!(guest_reply(output).await?, Reply::HttpBuffered) {
            return Err(invalid().into());
        }
        #[cfg(test)]
        super::installed_http::after_buffered().await;
        let mut pipe = File::from(input.as_handle().try_clone_to_owned()?);
        let released = self.publish(move || pipe.write_all(b"1")).await?;
        if !released {
            input.write_all(b"0").await?;
            input.flush().await?;
        }
        #[cfg(test)]
        super::installed_http::observe_release(
            released,
            command_is_live(&self.peer, self.deadline),
            self.peer.pid(),
        );
        Ok(())
    }
}

pub(super) async fn send_answer(
    input: &mut (impl AsyncWrite + Unpin),
    answer: &FetchAnswer,
) -> Result<(), HostError> {
    let bytes = serde_json::to_vec(answer).map_err(io::Error::from)?;
    write_frame(input, &bytes, FETCH_FRAME_BYTES).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests::{package, target};
    use navak_ipc::{
        Call, Client, ClientConfig, ConnectionContext, EventBus, Handler, Reply as IpcReply,
        Server, ServerConfig,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Registered(tokio::sync::mpsc::UnboundedSender<ConnectionContext>);

    impl Handler for Registered {
        async fn handle(&self, call: Call, ctx: ConnectionContext) -> Result<IpcReply, RpcError> {
            if !matches!(call, Call::Plugins(PluginRequest::List { .. })) {
                return Err(unavailable());
            }
            self.0.send(ctx).map_err(|_| unavailable())?;
            Ok(IpcReply::Plugins(Box::new(PluginResult::Page {
                plugins: Vec::new(),
                next_after: None,
            })))
        }
    }

    async fn invocation(service: &Plugins, owner: &ConnectionContext, review: &str) -> HttpCall {
        let (row, grant) = service.panel_grant("fetcher", review).await.unwrap();
        let pin = Arc::new(service.panels.clone().try_acquire_owned().unwrap());
        HttpCall {
            authority: Arc::new(Authority::new(
                service.clone(),
                row,
                grant,
                owner.clone(),
                pin,
            )),
            peer: Arc::new(PeerProcess::open(std::process::id()).unwrap()),
            deadline: Instant::now() + Duration::from_secs(60),
        }
    }

    async fn release(call: &HttpCall, writes: &Arc<AtomicUsize>) -> Option<bool> {
        let writes = Arc::clone(writes);
        call.publish(move || {
            writes.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .await
        .ok()
    }

    #[tokio::test]
    async fn http_body_release_requires_current_trust_installation_deadline_and_owner() {
        let folder = tempfile::tempdir().unwrap();
        let key = navak_update::testing::TestKey::generate().unwrap();
        let publishers = folder.path().join("plugins.toml");
        let trust = format!(
            "[[publishers]]\nid='tester'\npublic_key='{}'\n",
            key.public_base64()
        );
        std::fs::write(&publishers, &trust).unwrap();
        let archive = folder.path().join("fetcher.navakplugin");
        let manifest = b"format=1\nid='fetcher'\nname='Fetcher'\nversion='1.0.0'\napi='0.1.0'\npublisher='tester'\n[permissions]\nhttp_hosts=['api.example.test']\n";
        std::fs::write(&archive, package(&key, manifest, b"\0asm\x0d\0\x01\0")).unwrap();
        let service = Plugins::new(
            Store::open(folder.path().join("engine.db")).unwrap(),
            folder.path(),
            crate::secrets::Masking::detached(),
        );
        let path = archive.to_str().unwrap().to_owned();
        let peek = target(&service, PluginRequest::Inspect { path: path.clone() }).await;
        let saved = target(
            &service,
            PluginRequest::Install {
                path,
                review: peek.review,
            },
        )
        .await;
        let enable = |review, enabled| PluginRequest::SetEnabled {
            id: "fetcher".into(),
            review,
            enabled,
        };
        let active = target(&service, enable(saved.review, true)).await;

        let pipe = format!(r"\\.\pipe\navak-http-release-{}", uuid::Uuid::new_v4());
        let mut config = ServerConfig::new("fixture");
        config.pipe_name.clone_from(&pipe);
        let server = Server::bind(config, EventBus::new()).unwrap();
        let (observed, mut contexts) = tokio::sync::mpsc::unbounded_channel();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(server.serve(Arc::new(Registered(observed)), async {
            let _ = stopped.await;
        }));
        let mut config = ClientConfig::new("fixture", "fixture");
        config.pipe_name = pipe;
        let client = Client::connect_with(config).await.unwrap();
        client
            .plugins(PluginRequest::List { after: None })
            .await
            .unwrap();
        let owner = contexts.recv().await.unwrap();
        let call = invocation(&service, &owner, &active.review).await;
        let writes = Arc::new(AtomicUsize::new(0));
        assert_eq!(release(&call, &writes).await, Some(true));
        let expired = HttpCall {
            deadline: Instant::now(),
            ..call.clone()
        };
        assert_eq!(release(&expired, &writes).await, Some(false));
        std::fs::write(&publishers, "publishers=[]\n").unwrap();
        assert_eq!(release(&call, &writes).await, Some(false));
        std::fs::write(&publishers, trust).unwrap();
        let disabled = target(&service, enable(active.review, false)).await;
        let renewed = target(&service, enable(disabled.review, true)).await;
        assert_eq!(release(&call, &writes).await, Some(false));
        // Finish the stale invocation before the next one takes the single panel slot.
        drop((expired, call));
        let current = invocation(&service, &owner, &renewed.review).await;
        assert_eq!(release(&current, &writes).await, Some(true));
        drop(client);
        tokio::time::timeout(Duration::from_secs(5), owner.closed())
            .await
            .unwrap();
        assert_eq!(release(&current, &writes).await, Some(false));
        assert_eq!(writes.load(Ordering::Relaxed), 2);
        let _ = stop.send(());
        worker.await.unwrap().unwrap();
    }
}

use super::session_feed::{CancelPublication, SessionChannel, hold_publisher};
use super::*;
use crate::devices::reads::{PluginProject, visible_session};
use navak_core::model::{SessionClass, SessionId};
use navak_plugins::session_send::{MAX_MESSAGE_BYTES, SendAnswer};
use navak_store::PhoneHistorySource;
use navak_win::pipe_peer::PeerProcess;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

pub(super) struct Target {
    source: PhoneHistorySource,
    project: PluginProject,
    cwd: navak_files::HeldRoot,
}

impl Target {
    pub(super) async fn prepare(service: &Plugins, id: SessionId) -> Result<Arc<Self>, RpcError> {
        let store = service.store.clone();
        tokio::task::spawn_blocking(move || {
            let denied = || navak_ipc::roles::forbidden("plugins.manage");
            let source = visible_session(&store, &id).map_err(|_| denied())?;
            if source.class != SessionClass::Interactive {
                return Err(denied());
            }
            let project = PluginProject::pin(&source.project).ok_or_else(denied)?;
            let cwd = Root::pin_local_dir(Path::new(&source.cwd)).map_err(|_| denied())?;
            Ok(Arc::new(Self {
                source,
                project,
                cwd,
            }))
        })
        .await
        .map_err(|_| unavailable())?
    }
}

pub(super) struct WriteCall {
    target: Arc<Target>,
    process: PeerProcess,
    deadline: Instant,
}

impl WriteCall {
    pub(super) fn source(&self) -> &PhoneHistorySource {
        &self.target.source
    }

    /// Run the final SQLite COMMIT while the selected local project, directory,
    /// live command, cancellation guard and registered owner still match.
    pub(super) fn commit<T>(
        &self,
        caller: &navak_ipc::ConnectionContext,
        active: &Mutex<bool>,
        commit: impl FnOnce() -> navak_store::Result<T>,
    ) -> navak_store::Result<T> {
        use navak_store::Error::PluginSendDenied;
        let target = &self.target;
        target
            .project
            .while_current(&target.source.project, || {
                let current = Root::pin_local_dir(Path::new(&target.source.cwd))
                    .map_err(|_| PluginSendDenied)?;
                if current.identity().map_err(|_| PluginSendDenied)?
                    != target.cwd.identity().map_err(|_| PluginSendDenied)?
                {
                    return Err(PluginSendDenied);
                }
                let live = active.lock().unwrap_or_else(PoisonError::into_inner);
                if !*live {
                    return Err(PluginSendDenied);
                }
                caller
                    .if_registered_owner(|| {
                        if !command_is_live(&self.process, self.deadline) {
                            return Err(PluginSendDenied);
                        }
                        commit()
                    })
                    .unwrap_or(Err(PluginSendDenied))
            })
            .unwrap_or(Err(PluginSendDenied))
    }

    pub(super) fn start(
        target: Arc<Target>,
        pid: u32,
        timeout: Duration,
        outer_deadline: Instant,
    ) -> Result<Arc<Self>, RpcError> {
        let process = PeerProcess::open(pid).map_err(|_| unavailable())?;
        let deadline = outer_deadline.min(Instant::now() + timeout);
        Ok(Arc::new(Self {
            target,
            process,
            deadline,
        }))
    }
}

pub(super) fn command_is_live(process: &PeerProcess, deadline: Instant) -> bool {
    process.is_running().unwrap_or(false) && Instant::now() < deadline
}

impl SessionChannel {
    pub(super) async fn enqueue(&self, requested: &str, text: &str) -> SendAnswer {
        use navak_store::Error::PluginSendDenied;
        let Some(call) = self.write_call.as_ref().map(Arc::clone) else {
            return SendAnswer::Denied;
        };
        if requested != self.session.as_str() || text.trim().is_empty() {
            return SendAnswer::Denied;
        }
        if text.len() > MAX_MESSAGE_BYTES {
            return SendAnswer::Limit;
        }
        let Some(manager) = self.service.sender.as_ref() else {
            return SendAnswer::Unavailable;
        };
        let Ok((expected, grant)) = self.service.panel_grant(&self.package, &self.review).await
        else {
            return SendAnswer::Denied;
        };
        if !grant.granted.send_to_session {
            return SendAnswer::Denied;
        }

        // If the awaiting guest goes away, queued work must still pass the final gate.
        let lifetime = CancelPublication(Arc::new(Mutex::new(true)));
        let active = Arc::clone(&lifetime.0);
        let pin = Arc::clone(&self.pin);
        let caller = self.owner.clone();
        let config = self.service.config.clone();
        let package = self.package.clone();
        let result = manager
            .send_plugin_text(&self.session, text, move |write| {
                let _pin = pin;
                let write = write.for_plugin(&package, &expected, call.source())?;
                let _publisher = hold_publisher(&config, &grant).ok_or(PluginSendDenied)?;
                call.commit(&caller, &active, || write.commit())
            })
            .await;
        queue_receipt(result)
    }
}

fn queue_receipt(result: navak_sessions::Result<()>) -> SendAnswer {
    use navak_store::Error::PluginSendDenied;
    match result {
        Ok(()) => SendAnswer::Queued,
        Err(
            navak_sessions::Error::Store(PluginSendDenied | navak_store::Error::SessionNotFound(_))
            | navak_sessions::Error::BadRequest(_),
        ) => SendAnswer::Denied,
        // An actor can disappear after COMMIT but before its reply reaches the manager.
        Err(_) => SendAnswer::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_write_checks_the_command_deadline_and_the_held_host() {
        let process = PeerProcess::open(std::process::id()).unwrap();
        assert!(!command_is_live(&process, Instant::now()));
        assert!(command_is_live(
            &process,
            Instant::now() + Duration::from_secs(30)
        ));

        let mut child = navak_win::spawn::command(std::env::current_exe().unwrap())
            .arg("--list")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let held = PeerProcess::open(child.id()).unwrap();
        assert!(child.wait().unwrap().success());
        assert!(!command_is_live(
            &held,
            Instant::now() + Duration::from_secs(30)
        ));
    }

    #[test]
    fn a_lost_actor_reply_keeps_the_queue_receipt_unconfirmed() {
        let id = SessionId("11111111-1111-4111-8111-111111111111".into());
        assert_eq!(
            queue_receipt(Err(navak_sessions::Error::Deleted(id))),
            SendAnswer::Unavailable
        );
        assert_eq!(
            queue_receipt(Err(navak_store::Error::PluginSendDenied.into())),
            SendAnswer::Denied
        );
        assert_eq!(queue_receipt(Ok(())), SendAnswer::Queued);
    }
}

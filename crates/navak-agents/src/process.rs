use std::path::Path;
use std::sync::Arc;

use tokio::process::Command;

use crate::{Error, Result};

#[cfg(windows)]
pub(crate) use navak_win::Job;
#[cfg(any(windows, target_os = "linux"))]
pub(crate) use navak_win::spawn::command;
#[cfg(windows)]
pub(crate) use tokio::process::Child;

#[cfg(target_os = "linux")]
pub(crate) use linux::{Child, Job};

// Keep the raw Linux child private: only Child::wait may reap the leader.
pub(crate) fn take_stdio(
    child: &mut Child,
) -> Option<(
    tokio::process::ChildStdin,
    tokio::process::ChildStdout,
    tokio::process::ChildStderr,
)> {
    #[cfg(target_os = "linux")]
    let child = &mut child.child;
    Some((
        child.stdin.take()?,
        child.stdout.take()?,
        child.stderr.take()?,
    ))
}

pub(crate) enum Adapter {
    Claude,
    Codex,
    Acp,
}

#[cfg(windows)]
pub(crate) fn spawn(
    mut command: Command,
    executable: &Path,
    session: Option<&str>,
    _: Adapter,
) -> Result<(Child, Arc<Job>, u32)> {
    let job = navak_win::pipe_peer::new_agent_job(session).map_err(Error::Job)?;
    let spawn_error = |source| Error::Spawn {
        program: executable.to_owned(),
        source,
    };
    let mut child = command
        .creation_flags(navak_win::spawn::no_window_flags(
            navak_win::CREATE_SUSPENDED,
        ))
        .kill_on_drop(true)
        .spawn()
        .map_err(spawn_error)?;
    let pid = child
        .id()
        .ok_or_else(|| spawn_error(std::io::Error::other("process exited at once")))?;
    if let Err(err) = job.assign_pid(pid) {
        let _ = child.start_kill();
        return Err(Error::Job(err));
    }
    if let Err(err) = navak_win::resume_process(pid) {
        let _ = job.terminate(1);
        return Err(spawn_error(std::io::Error::other(format!(
            "could not resume the suspended process: {err}"
        ))));
    }
    Ok((child, job, pid))
}

#[cfg(target_os = "linux")]
pub(crate) fn spawn(
    command: Command,
    executable: &Path,
    _: Option<&str>,
    adapter: Adapter,
) -> Result<(Child, Arc<Job>, u32)> {
    if !matches!(adapter, Adapter::Codex) {
        return Err(Error::Unsupported("this agent on Linux"));
    }
    linux::spawn(command, executable)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::os::fd::OwnedFd;
    use std::process::ExitStatus;
    use std::sync::Mutex;

    use rustix::process::{Pid, PidfdFlags, Signal, getpgid, kill_process_group, pidfd_open};
    use tokio::io::unix::AsyncFd;

    use super::*;

    // Only Child creates this capability. Its direct, unreaped child pins the
    // numeric PID until the capability has been revoked under the same lock.
    #[derive(Debug)]
    pub(crate) struct Job {
        pub(crate) pid: Pid,
        signal_allowed: Mutex<bool>,
    }

    impl Job {
        pub(crate) fn terminate(&self, _: u32) -> io::Result<()> {
            let mut allowed = self
                .signal_allowed
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            if *allowed {
                let pid = self.pid;
                use rustix::process::{WaitId, WaitIdOptions, waitid};
                // Confirm that this is still our waitable child without reaping it.
                rustix::io::retry_on_intr(|| {
                    waitid(
                        WaitId::Pid(pid),
                        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
                    )
                })?;
                if getpgid(Some(pid))? != pid {
                    return Err(io::Error::other(
                        "agent is outside its original process group",
                    ));
                }
                kill_process_group(pid, Signal::KILL)?;
                *allowed = false;
            }
            Ok(())
        }

        fn retire(&self) {
            if let Err(err) = self.terminate(1) {
                tracing::warn!(%err, "could not terminate the owned process group");
                *self
                    .signal_allowed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = false;
            }
        }
    }

    #[derive(Debug)]
    pub(crate) struct Child {
        pub(super) child: tokio::process::Child,
        // The kernel closes this last writer even when the manager cannot run Drop.
        _owner: Arc<OwnedFd>,
        job: Arc<Job>,
        exit: Arc<AsyncFd<OwnedFd>>,
        watcher: tokio::task::JoinHandle<()>,
    }

    impl Child {
        pub(crate) fn id(&self) -> Option<u32> {
            self.child.id()
        }

        pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
            // pidfd readiness observes exit without releasing the leader PID.
            // Clean up grandchildren still holding stdout before reaping.
            let _ready = self.exit.readable().await?;
            self.job.terminate(1)?;
            self.child.wait().await
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            self.watcher.abort();
            self.job.retire();
        }
    }

    pub(super) fn spawn(mut command: Command, executable: &Path) -> Result<(Child, Arc<Job>, u32)> {
        let spawn_error = |source| Error::Spawn {
            program: executable.to_owned(),
            source,
        };
        let owner =
            navak_win::linux_owner::watch_owner(command.as_std_mut()).map_err(spawn_error)?;
        let child = command.kill_on_drop(true).spawn().map_err(spawn_error)?;
        let pid = child
            .id()
            .and_then(|raw| Pid::from_raw(raw as i32))
            .ok_or_else(|| spawn_error(io::Error::other("missing child pid")))?;
        let job = Arc::new(Job {
            pid,
            signal_allowed: Mutex::new(true),
        });
        // OwnedFd stays in AsyncFd until deregistration. No code can close,
        // replace or read its fd through another owner.
        #[allow(deprecated)]
        let exit = pidfd_open(pid, PidfdFlags::empty())
            .map_err(io::Error::from)
            .and_then(AsyncFd::new)
            .inspect_err(|_| job.retire())
            .map_err(spawn_error)?;
        let exit = Arc::new(exit);
        let watcher = tokio::spawn({
            let exit = exit.clone();
            let job = job.clone();
            async move {
                // A grandchild may hold all three pipes after the leader dies.
                // Observe the pidfd independently of protocol EOF.
                if exit.readable().await.is_ok()
                    && let Err(err) = job.terminate(1)
                {
                    tracing::warn!(%err, "could not clean up descendants after leader exit");
                }
            }
        });
        Ok((
            Child {
                child,
                _owner: owner,
                exit,
                watcher,
                job: job.clone(),
            },
            job,
            pid.as_raw_pid() as u32,
        ))
    }
}

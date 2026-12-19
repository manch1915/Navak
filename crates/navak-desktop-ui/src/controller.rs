//! Start a read-only Codex turn and collect its result away from the window thread.
use std::io::{self, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::{env, thread};

use crate::events::{Reply, read_reply};
use navak_win::unix_window::WindowHandler;
use rustix::io::{Errno, retry_on_intr};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};

const MAX_PROMPT: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct Chat {
    session: Option<(PathBuf, String)>,
    running: Option<Turn>,
}

struct Turn {
    child: Child,
    folder: PathBuf,
    events: Receiver<Result<Reply, String>>,
    parsed: Option<Reply>,
    status: Option<ExitStatus>,
}

impl WindowHandler for Chat {
    fn send(&mut self, folder: &Path, prompt: &str) -> Result<(), String> {
        if self.running.is_some() {
            return Err("A turn is already running.".into());
        }
        if prompt.trim().is_empty() || prompt.len() > MAX_PROMPT {
            return Err("Enter a message of up to 64 KiB.".into());
        }
        if !folder.is_absolute() || !folder.is_dir() {
            return Err("Choose an existing project folder.".into());
        }
        let folder = folder
            .canonicalize()
            .map_err(|_| "Cannot open that project folder.")?;
        let mut command = navak_win::spawn::command(codex_path()?);
        command.current_dir(&folder).process_group(0).args([
            "exec",
            "--sandbox",
            "read-only",
            "-c",
            "approval_policy=\"never\"",
            "--ignore-user-config",
            "-c",
            "mcp_servers={}",
            "-c",
            "web_search=\"disabled\"",
            "--skip-git-repo-check",
            "--json",
        ]);
        if let Some((_, id)) = self.session.as_ref().filter(|(p, _)| p == &folder) {
            command.args(["resume", id]);
        }
        let mut child = command
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not start Codex: {e}"))?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = finish_group(&mut child, true);
            return Err("Could not open the Codex message stream.".into());
        };
        let (tx, rx) = channel();
        let input = prompt.as_bytes().to_vec();
        // stdin and stdout can both exceed a pipe buffer. Drain output while the writer runs.
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        thread::spawn(move || {
            let _ = tx.send(read_reply(BufReader::new(stdout)));
        });
        self.running = Some(Turn {
            child,
            folder,
            events: rx,
            parsed: None,
            status: None,
        });
        Ok(())
    }

    fn poll(&mut self) -> Option<Result<String, String>> {
        let turn = self.running.as_mut()?;
        if turn.status.is_none() {
            match finish_group(&mut turn.child, false) {
                Ok(status) => turn.status = status,
                Err(e) => {
                    self.stop();
                    return Some(Err(format!("Could not read the Codex exit status: {e}")));
                }
            }
        }
        if turn.parsed.is_none() {
            match turn.events.try_recv() {
                Ok(Ok(reply)) => turn.parsed = Some(reply),
                Ok(Err(e)) => {
                    self.stop();
                    return Some(Err(e));
                }
                Err(TryRecvError::Disconnected) => {
                    self.stop();
                    return Some(Err("The reply stream closed unexpectedly.".into()));
                }
                Err(TryRecvError::Empty) => return None,
            }
        }
        let status = turn.status?;
        let turn = self.running.take()?;
        let reply = turn.parsed?;
        if !status.success() || !reply.completed || reply.text.trim().is_empty() {
            return Some(Err(
                "Codex did not complete this turn. Check its sign-in and connection in a terminal."
                    .into(),
            ));
        }
        if reply.session.is_none()
            && !self
                .session
                .as_ref()
                .is_some_and(|(p, _)| p == &turn.folder)
        {
            return Some(Err(
                "Codex did not return a conversation ID. Start a new chat to try again.".into(),
            ));
        }
        if let Some(id) = reply.session {
            self.session = Some((turn.folder, id));
        }
        Some(Ok(reply.text))
    }

    fn reset(&mut self) {
        self.stop();
        self.session = None;
    }

    fn stop(&mut self) {
        if let Some(mut turn) = self.running.take()
            && turn.status.is_none()
        {
            let _ = finish_group(&mut turn.child, true);
        }
    }
}

fn finish_group(child: &mut Child, cancel: bool) -> io::Result<Option<ExitStatus>> {
    let pid = Pid::from_child(child);
    // Keep the group ID reserved until signals have been delivered. Group members
    // may outlive the leader while holding the CLI's stdout pipe open.
    let state = retry_on_intr(|| {
        waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        )
    })?;
    if state.is_none() && !cancel {
        return Ok(None);
    }
    let group = kill_process_group(pid, Signal::KILL);
    if cancel {
        let _ = child.kill();
    }
    let exit = child.wait()?;
    // An already-empty group has nothing left to terminate.
    match group {
        Ok(()) | Err(Errno::SRCH) => Ok(Some(exit)),
        // Darwin excludes zombies when signalling a group. A group containing
        // just the exited leader can return EPERM until wait() reaps it.
        #[cfg(target_os = "macos")]
        Err(Errno::PERM)
            if state.is_some()
                && rustix::process::test_kill_process_group(pid) == Err(Errno::SRCH) =>
        {
            Ok(Some(exit))
        }
        Err(e) => Err(e.into()),
    }
}

fn executable(p: &Path) -> bool {
    p.is_absolute()
        && p.metadata()
            .is_ok_and(|s| s.is_file() && s.permissions().mode() & 0o111 != 0)
}

fn codex_path() -> Result<PathBuf, String> {
    if let Some(p) = env::var_os("NAVAK_CODEX_BIN") {
        let path = PathBuf::from(p);
        return executable(&path)
            .then_some(path)
            .ok_or_else(|| "NAVAK_CODEX_BIN must name an absolute, executable file.".into());
    }
    let path = env::var_os("PATH").unwrap_or_default();
    let home_bin = env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin"));
    env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .chain([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ])
        .chain(home_bin)
        .map(|dir| dir.join("codex"))
        .find(|p| executable(p))
        .ok_or_else(|| "Install Codex CLI, sign in with codex login, then try again.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead as _;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn fixture(script: &str) -> (Chat, Receiver<()>) {
        let mut child = navak_win::spawn::command("/bin/sh")
            .args(["-c", script])
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut ready = String::new();
        reader.read_line(&mut ready).unwrap();
        assert_eq!(ready, "ready\n");
        let (tx, events) = channel();
        let (closed, eof) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(read_reply(reader));
            let _ = closed.send(());
        });
        let turn = Turn {
            child,
            folder: env::temp_dir(),
            events,
            parsed: None,
            status: None,
        };
        (
            Chat {
                running: Some(turn),
                ..Chat::default()
            },
            eof,
        )
    }

    #[test]
    fn an_exited_leader_without_descendants_keeps_its_exit_status() {
        let mut child = navak_win::spawn::command("/bin/sh")
            .args(["-c", "exit 23"])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = Pid::from_child(&child);
        retry_on_intr(|| {
            waitid(
                WaitId::Pid(pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
            )
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            finish_group(&mut child, false).unwrap().unwrap().code(),
            Some(23)
        );
    }

    #[test]
    fn leader_exit_closes_inherited_stdout_and_preserves_reply() {
        // The waiting grandchild holds the writer past the shell's successful exit.
        let (mut chat, _eof) = fixture(concat!(
            "sleep 6 &\n",
            "printf 'ready\\n'\n",
            "echo '{\"type\":\"thread.started\",\"thread_id\":\"test-id\"}'\n",
            "echo '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"reply\"}}'\n",
            "echo '{\"type\":\"turn.completed\"}'\n",
        ));
        let deadline = Instant::now() + Duration::from_secs(2);
        let answer = loop {
            if let Some(answer) = chat.poll() {
                break answer;
            }
            if Instant::now() > deadline {
                chat.stop();
                panic!("the reply pipe stayed open after the group leader exited");
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(answer.as_deref(), Ok("reply"));
    }

    #[test]
    fn stop_and_window_cleanup_close_inherited_stdout() {
        for close in [false, true] {
            let (mut chat, eof) = fixture("sleep 6 & printf 'ready\\n'; wait");
            if close {
                chat.reset();
            } else {
                chat.stop();
            }
            eof.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(chat.running.is_none());
        }
    }
}

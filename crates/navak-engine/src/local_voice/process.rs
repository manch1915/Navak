//! Only the installed sibling can receive these pipes and the owner's model selection.

use std::fs::{File, OpenOptions};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use navak_core::paths::Paths;
use navak_voice::wire::{MAX_FRAME_BYTES, Operation, Reply, Request, VERSION};
use navak_voice::{ModelSpec, model_path, replacements_path};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader,
};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

use super::{Result, VoiceError};

pub(super) struct Prepared {
    pub(super) command: Command,
    // Keep write/delete sharing denied through CreateProcess.
    pub(super) _image: File,
}

pub(super) fn prepare(paths: &Paths, model: &ModelSpec) -> Result<Prepared> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|_| VoiceError::Unavailable)?;
    let install = exe.parent().ok_or(VoiceError::Unavailable)?;
    prepare_at(install, paths, model)
}

fn prepare_at(install: &Path, paths: &Paths, model: &ModelSpec) -> Result<Prepared> {
    let program = install.join("navak-voice.exe");
    let image = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(&program)
        .map_err(|_| VoiceError::Unavailable)?;
    let metadata = image.metadata().map_err(|_| VoiceError::Unavailable)?;
    if !metadata.is_file()
        || metadata.file_attributes() & 0x400 != 0
        || program
            .canonicalize()
            .map_err(|_| VoiceError::Unavailable)?
            .parent()
            != Some(install)
    {
        return Err(VoiceError::Unavailable);
    }
    let model_file = model_path(paths.data_dir(), model);
    let dictionary = replacements_path(paths.config_dir());
    if !model_file.is_absolute() || !dictionary.is_absolute() {
        return Err(VoiceError::Unavailable);
    }
    let mut command = Command::from(navak_win::spawn::command(program));
    command
        .env_clear()
        .envs(
            ["SystemRoot", "WINDIR"]
                .into_iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
        )
        .current_dir(install)
        .args(["--stdio-v1", "--model", model.id, "--model-path"])
        .arg(model_file)
        .arg("--dictionary-path")
        .arg(dictionary);
    Ok(Prepared {
        command,
        _image: image,
    })
}

pub(super) struct Helper {
    child: Child,
    pub(super) job: Arc<navak_win::Job>,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Helper {
    pub(super) fn spawn(mut prepared: Prepared) -> Result<Self> {
        let job = navak_win::pipe_peer::new_agent_job(None).map_err(|_| VoiceError::Unavailable)?;
        let mut child = prepared
            .command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(navak_win::spawn::no_window_flags(
                navak_win::CREATE_SUSPENDED,
            ))
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| VoiceError::Unavailable)?;
        let pid = child.id().ok_or(VoiceError::Unavailable)?;
        job.assign_pid(pid).map_err(|_| VoiceError::Unavailable)?;
        let input = child.stdin.take().ok_or(VoiceError::Unavailable)?;
        let output = BufReader::new(child.stdout.take().ok_or(VoiceError::Unavailable)?);
        navak_win::resume_process(pid).map_err(|_| VoiceError::Unavailable)?;
        Ok(Self {
            child,
            job,
            input,
            output,
        })
    }

    pub(super) async fn ready(&mut self) -> Result<()> {
        if self.reply().await? == (Reply::Ready { version: VERSION }) {
            Ok(())
        } else {
            Err(VoiceError::Unavailable)
        }
    }

    async fn send(&mut self, op: Operation) -> Result<()> {
        let mut bytes = serde_json::to_vec(&Request { op }).map_err(|_| VoiceError::Unavailable)?;
        bytes.push(b'\n');
        self.input
            .write_all(&bytes)
            .await
            .map_err(|_| VoiceError::Unavailable)?;
        self.input
            .flush()
            .await
            .map_err(|_| VoiceError::Unavailable)
    }

    pub(super) async fn start(&mut self) -> Result<()> {
        self.send(Operation::Start).await?;
        match self.reply().await? {
            Reply::Started {} => Ok(()),
            _ => Err(VoiceError::Unavailable),
        }
    }

    pub(super) async fn finish(&mut self) -> Result<String> {
        self.send(Operation::Finish).await?;
        match self.reply().await? {
            Reply::Finished { text } => Ok(text),
            _ => Err(VoiceError::Unavailable),
        }
    }

    pub(super) async fn seal(&mut self) -> Result<()> {
        self.send(Operation::Seal).await?;
        match self.reply().await? {
            Reply::Sealed {} => Ok(()),
            _ => Err(VoiceError::Unavailable),
        }
    }

    pub(super) async fn reply(&mut self) -> Result<Reply> {
        read_reply(&mut self.output).await
    }

    pub(super) async fn unsolicited(&mut self) {
        // Cancellation-safe: a pending control operation cannot consume a partial frame.
        let _ = self.output.fill_buf().await;
    }

    #[cfg(test)]
    pub(super) async fn skip_test_banner(&mut self) -> Result<()> {
        let mut limited = (&mut self.output).take(4096);
        loop {
            let mut line = Vec::new();
            limited
                .read_until(b'\n', &mut line)
                .await
                .map_err(|_| VoiceError::Unavailable)?;
            if line == b"VOICE-FIXTURE\n" || line == b"VOICE-FIXTURE\r\n" {
                return Ok(());
            }
            if line.is_empty() {
                return Err(VoiceError::Unavailable);
            }
        }
    }

    pub(super) async fn stop(mut self, recording: bool) -> Result<()> {
        if recording {
            // A wedged microphone driver or recognizer must not delay revocation.
            let _ = timeout(Duration::from_millis(100), self.send(Operation::Cancel)).await;
        }
        self.job.terminate(1).map_err(|_| VoiceError::Unavailable)?;
        timeout(Duration::from_secs(3), async {
            self.child
                .wait()
                .await
                .map_err(|_| VoiceError::Unavailable)?;
            while self
                .job
                .accounting()
                .map_err(|_| VoiceError::Unavailable)?
                .active_processes
                != 0
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(())
        })
        .await
        .map_err(|_| VoiceError::Unavailable)?
    }
}

async fn read_reply(input: &mut (impl AsyncBufRead + Unpin)) -> Result<Reply> {
    // Never allocate in proportion to an unterminated line from the child.
    let mut bytes = Vec::new();
    input
        .take(MAX_FRAME_BYTES as u64 + 1)
        .read_until(b'\n', &mut bytes)
        .await
        .map_err(|_| VoiceError::Unavailable)?;
    if bytes.pop() != Some(b'\n') {
        return Err(VoiceError::Unavailable);
    }
    match serde_json::from_slice(&bytes).map_err(|_| VoiceError::Unavailable)? {
        Reply::Error { code } => Err(VoiceError::Helper(code)),
        reply => Ok(reply),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_pinned_image_catalog_model_and_owner_dictionary_reach_the_command() {
        let home = tempfile::tempdir().unwrap();
        let install = home.path().canonicalize().unwrap();
        let paths = Paths::under(&install.join("fixture"));
        let model = &navak_voice::MODELS[1];
        let program = install.join("navak-voice.exe");
        std::fs::write(&program, b"synthetic image").unwrap();
        let prepared = prepare_at(&install, &paths, model).unwrap();
        let command = prepared.command.as_std();
        assert_eq!(command.get_program(), program.as_os_str());
        let expected: [std::ffi::OsString; 7] = [
            "--stdio-v1".into(),
            "--model".into(),
            model.id.into(),
            "--model-path".into(),
            model_path(paths.data_dir(), model).into_os_string(),
            "--dictionary-path".into(),
            replacements_path(paths.config_dir()).into_os_string(),
        ];
        assert!(
            command
                .get_args()
                .eq(expected.iter().map(|a| a.as_os_str()))
        );
        assert!(
            command
                .get_envs()
                .all(|(k, _)| k == "SystemRoot" || k == "WINDIR")
        );
        assert!(std::fs::rename(&program, install.join("replaced.exe")).is_err());
        drop(prepared);
        std::fs::rename(&program, install.join("replaced.exe")).unwrap();
    }

    #[tokio::test]
    async fn frame_budget_includes_every_escaped_byte_before_the_newline() {
        let mut exact = br#"{"type":"finished","text":""#.to_vec();
        exact.resize(MAX_FRAME_BYTES - 2, b'x');
        exact.extend_from_slice(b"\"}\n");
        assert!(matches!(
            read_reply(&mut exact.as_slice()).await,
            Ok(Reply::Finished { .. })
        ));
        exact.insert(0, b' ');
        assert!(read_reply(&mut exact.as_slice()).await.is_err());
        assert!(
            read_reply(&mut &b"{\"type\":\"started\"}"[..])
                .await
                .is_err()
        );
        assert!(
            read_reply(&mut &b"{\"type\":\"started\",\"value\":1}\n"[..])
                .await
                .is_err()
        );
    }
}

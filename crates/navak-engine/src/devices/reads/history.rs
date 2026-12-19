//! Passive pages from a local conversation file: no IPC client, CLI or tool is started.
use super::{ReadError, Source, masked};
use crate::secrets::Masking;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use navak_core::model::AgentKind;
use navak_files::{PinnedLocalFile, RelPath, Root};
use navak_store::PhoneHistorySource;
use serde::Serialize;
use serde_json::Value;
use sha2::Sha256;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

const WINDOW: u64 = 512 * 1024;

#[derive(Serialize, Default)]
pub(super) struct Page {
    messages: Vec<Message>,
    next_cursor: Option<String>,
    #[serde(skip)]
    file: Option<HistoryFile>,
}

struct HistoryFile {
    pinned: PinnedLocalFile,
    length: u64,
    modified: std::time::SystemTime,
}
impl Page {
    pub(super) fn current_file(&mut self) -> bool {
        let Some(file) = self.file.as_mut() else {
            return true;
        };
        verify_file(&mut file.pinned).is_ok()
            && file
                .pinned
                .file()
                .metadata()
                .is_ok_and(|m| m.len() == file.length && m.modified().ok() == Some(file.modified))
    }

    pub(super) fn plugin_json(&self) -> Result<String, ReadError> {
        serde_json::to_string(&self.messages).map_err(|_| ReadError::Unavailable)
    }
}

#[derive(Serialize)]
struct Message {
    role: &'static str,
    text: String,
}

pub(super) fn page(
    source: &Source,
    session: &PhoneHistorySource,
    before: Option<&str>,
    limit: usize,
) -> Result<Page, ReadError> {
    if !session.supports_phone_chat() {
        return Err(ReadError::ChatUnsupported);
    }
    let Some(agent_id) = session.agent_session_id.as_deref() else {
        return if before.is_some() {
            Err(ReadError::Stale)
        } else {
            Ok(Page::default())
        };
    };
    let uuid = uuid::Uuid::parse_str(agent_id).map_err(|_| ReadError::Unavailable)?;
    if uuid.to_string() != agent_id {
        return Err(ReadError::Unavailable);
    }
    let mut pinned = match session.agent {
        AgentKind::Claude => {
            let root = source.claude.as_deref().ok_or(ReadError::Unavailable)?;
            let leaf = format!("{agent_id}.jsonl");
            let relative = if let Some(known) = &session.transcript_path {
                let relative = relative_to(root, Path::new(known))?;
                if relative.components().count() != 2 || !relative.ends_with(&leaf) {
                    return Err(ReadError::Unavailable);
                }
                relative.to_str().ok_or(ReadError::Unavailable)?.to_owned()
            } else {
                let folder = navak_agents::claude::transcript::encode_cwd(&session.cwd);
                format!("{folder}/{leaf}")
            };
            open(root, &relative)?
        }
        AgentKind::Codex if session.builtin => codex_file(
            source.codex.as_deref().ok_or(ReadError::Unavailable)?,
            session,
            &uuid,
        )?,
        AgentKind::Codex => {
            let paths = source
                .provider_paths
                .as_ref()
                .ok_or(ReadError::Unavailable)?;
            let root = paths.responses_home(&session.id).join("sessions");
            codex_file(&root, session, &uuid)?
        }
        AgentKind::Other(_) => return Err(ReadError::Unavailable),
    };
    verify_file(&mut pinned)?;
    let file = pinned.file();
    let metadata = file.metadata().map_err(|_| ReadError::Unavailable)?;
    let len = metadata.len();
    let stamp = metadata.modified().map_err(|_| ReadError::Unavailable)?;
    if session.agent == AgentKind::Codex {
        verify_codex_header(file, agent_id, &session.cwd)?;
    }
    let session_key = format!("{}:{agent_id}", session.id);
    let end = match before {
        None => len,
        Some(cursor) => {
            let (offset, signature) = cursor.split_once('.').ok_or(ReadError::Invalid)?;
            let offset = offset.parse::<u64>().map_err(|_| ReadError::Invalid)?;
            if offset == 0 || offset > len {
                return Err(ReadError::Stale);
            }
            let mac = cursor_mac(file, source, &session_key, offset)?;
            let tag = URL_SAFE_NO_PAD
                .decode(signature)
                .map_err(|_| ReadError::Invalid)?;
            mac.verify_slice(&tag).map_err(|_| ReadError::Stale)?;
            offset
        }
    };
    let start = end.saturating_sub(WINDOW);
    file.seek(SeekFrom::Start(start))
        .map_err(|_| ReadError::Unavailable)?;
    let mut bytes = vec![0; (end - start) as usize];
    file.read_exact(&mut bytes).map_err(|_| ReadError::Stale)?;
    source.masking.redactor().ok_or(ReadError::Unavailable)?;
    let mut messages = Vec::new();
    let mut pos = bytes.len();
    // A cursor inside an oversized line means the next request must skip its
    // remaining prefix too. Only complete JSON lines enter the projection.
    let mut skip_partial = end < len && bytes.last() != Some(&b'\n');
    let mut next = 0u64;
    while pos > 0 {
        let finish = if bytes[pos - 1] == b'\n' {
            pos - 1
        } else {
            pos
        };
        let begin = bytes[..finish]
            .iter()
            .rposition(|b| *b == b'\n')
            .map(|index| index + 1);
        if start > 0 && begin.is_none() {
            next = if pos == bytes.len() {
                start
            } else {
                start + pos as u64
            };
            break;
        }
        let begin = begin.unwrap_or(0);
        if !skip_partial
            && let Some(message) =
                visible(&bytes[begin..finish], session, agent_id, &source.masking)
        {
            messages.push(message);
        }
        pos = begin;
        skip_partial = false;
        if messages.len() == limit {
            next = start + pos as u64;
            break;
        }
    }
    messages.reverse();
    let next_cursor = if next > 0 {
        let digest = cursor_mac(file, source, &session_key, next)?
            .finalize()
            .into_bytes();
        Some(format!("{next}.{}", URL_SAFE_NO_PAD.encode(digest)))
    } else {
        None
    };
    let after = file.metadata().map_err(|_| ReadError::Unavailable)?;
    if len != after.len() || after.modified().ok() != Some(stamp) {
        return Err(ReadError::Stale);
    }
    verify_file(&mut pinned)?;
    Ok(Page {
        messages,
        next_cursor,
        file: Some(HistoryFile {
            pinned,
            length: len,
            modified: stamp,
        }),
    })
}

fn cursor_mac(
    file: &mut File,
    source: &Source,
    id: &str,
    offset: u64,
) -> Result<Hmac<Sha256>, ReadError> {
    let start = offset.saturating_sub(64);
    let mut sample = [0; 64];
    let prefix = &mut sample[..(offset - start) as usize];
    file.seek(SeekFrom::Start(start))
        .and_then(|_| file.read_exact(prefix))
        .map_err(|_| ReadError::Stale)?;
    let mut mac =
        Hmac::<Sha256>::new_from_slice(&source.cursor_key).map_err(|_| ReadError::Unavailable)?;
    mac.update(id.as_bytes());
    mac.update(&offset.to_le_bytes());
    mac.update(prefix);
    Ok(mac)
}

fn relative_to<'a>(root: &Path, known: &'a Path) -> Result<&'a Path, ReadError> {
    // Windows canonical paths in the import index may carry a verbatim drive prefix.
    fn plain(path: &Path) -> Option<&Path> {
        let p = path.to_str()?;
        Some(Path::new(p.strip_prefix(r"\\?\").unwrap_or(p)))
    }
    plain(known)
        .and_then(|f| plain(root).and_then(|r| f.strip_prefix(r).ok()))
        .ok_or(ReadError::Unavailable)
}

fn open(root: &Path, relative: &str) -> Result<PinnedLocalFile, ReadError> {
    if !super::local_volume(root) {
        return Err(ReadError::Unavailable);
    }
    let path = RelPath::parse(relative).map_err(|_| ReadError::Unavailable)?;
    Root::pin_local_file(root, &path).map_err(|_| ReadError::Unavailable)
}

fn verify_file(pinned: &mut PinnedLocalFile) -> Result<(), ReadError> {
    pinned.check_plain().map_err(|_| ReadError::Unavailable)?;
    if navak_win::file_links::link_count(pinned.file()).ok() != Some(1) {
        return Err(ReadError::Unavailable);
    }
    Ok(())
}

fn same_cwd(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.strip_prefix(r"\\?\").unwrap_or(s).replace('/', "\\");
    norm(a).eq_ignore_ascii_case(&norm(b))
}

fn verify_codex_header(file: &mut File, id: &str, cwd: &str) -> Result<(), ReadError> {
    const HEADER: u64 = 64 * 1024;
    let mut line = Vec::new();
    BufReader::new(file.take(HEADER + 1))
        .read_until(b'\n', &mut line)
        .map_err(|_| ReadError::Unavailable)?;
    if line.len() > HEADER as usize {
        return Err(ReadError::Unavailable);
    }
    let meta: Value = serde_json::from_slice(&line).map_err(|_| ReadError::Unavailable)?;
    let payload = &meta["payload"];
    if meta["type"] != "session_meta"
        || payload["id"] != id
        || !payload["cwd"]
            .as_str()
            .is_some_and(|path| same_cwd(path, cwd))
        || !matches!(
            payload["source"].as_str(),
            Some("cli" | "vscode" | "exec" | "appServer")
        )
        || [
            "forked_from_id",
            "parent_thread_id",
            "agent_role",
            "agent_nickname",
        ]
        .iter()
        .any(|k| !payload[*k].is_null())
    {
        return Err(ReadError::Unavailable);
    }
    Ok(())
}

// A stored Codex rollout path must agree with the registered thread and lie
// below the configured local sessions root. Ordinary v7 threads can also be
// found from their creation date without walking the entire history tree.
fn codex_file(
    root: &Path,
    session: &PhoneHistorySource,
    id: &uuid::Uuid,
) -> Result<PinnedLocalFile, ReadError> {
    if !super::local_volume(root) {
        return Err(ReadError::Unavailable);
    }
    let suffix = format!("-{id}.jsonl");
    let matches_name = |name: &str| name.starts_with("rollout-") && name.ends_with(&suffix);
    if let Some(known) = session.transcript_path.as_ref().map(Path::new) {
        let relative = relative_to(root, known)?;
        let parts: Vec<_> = relative.iter().filter_map(|part| part.to_str()).collect();
        if parts.len() != 4
            || !matches_name(parts[3])
            || !parts[..3]
                .iter()
                .zip([4, 2, 2])
                .all(|(s, len)| s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(ReadError::Unavailable);
        }
        return open(root, relative.to_str().ok_or(ReadError::Unavailable)?);
    }
    let b = id.as_bytes();
    let when = if b[6] >> 4 == 7 {
        i64::from_be_bytes([0, 0, b[0], b[1], b[2], b[3], b[4], b[5]])
    } else {
        session.created_at
    };
    for shift in [0, -86_400_000, 86_400_000] {
        let Some(stamp) = when
            .checked_add(shift)
            .and_then(|t| jiff::Timestamp::from_millisecond(t).ok())
        else {
            continue;
        };
        let stamp = stamp.to_string();
        let Some(day) = stamp.get(..10) else { continue };
        let folder = root.join(day.replace('-', "/"));
        let Ok(_hold) = Root::pin_local_dir(&folder) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.take(512).flatten() {
            let name = entry.file_name();
            if let Some(name) = name.to_str().filter(|n| matches_name(n)) {
                return open(root, &format!("{}/{}", day.replace('-', "/"), name));
            }
        }
    }
    Err(ReadError::Unavailable)
}

fn visible(
    line: &[u8],
    session: &PhoneHistorySource,
    agent_id: &str,
    masking: &Masking,
) -> Option<Message> {
    let record: Value = serde_json::from_slice(line).ok()?;
    let agent = session.agent;
    let (role, blocks) = match agent {
        AgentKind::Claude => {
            if ["isSidechain", "isMeta", "isCompactSummary"]
                .iter()
                .any(|key| record.get(*key).is_some_and(|v| v.as_bool() != Some(false)))
                || record
                    .get("parent_tool_use_id")
                    .is_some_and(|v| !v.is_null())
                || record["sessionId"].as_str() != Some(agent_id)
                || !record["cwd"]
                    .as_str()
                    .is_some_and(|path| same_cwd(path, &session.cwd))
            {
                return None;
            }
            let role = match record.get("type")?.as_str()? {
                "user" => "user",
                "assistant" => "assistant",
                _ => return None,
            };
            let message = record.get("message")?;
            if message
                .get("role")
                .is_some_and(|v| v.as_str() != Some(role))
            {
                return None;
            }
            (role, message.get("content")?)
        }
        AgentKind::Codex => {
            if record.get("type")?.as_str()? != "response_item" {
                return None;
            }
            let payload = record.get("payload")?;
            if payload.get("type")?.as_str()? != "message" {
                return None;
            }
            if payload
                .get("recipient")
                .is_some_and(|v| !v.is_null() && v.as_str() != Some("all"))
                || payload.get("channel").is_some_and(|v| {
                    !v.is_null() && !matches!(v.as_str(), Some("final" | "commentary"))
                })
                || payload.get("phase").is_some_and(|v| {
                    !v.is_null() && !matches!(v.as_str(), Some("commentary" | "final_answer"))
                })
            {
                return None;
            }
            let role = match payload.get("role")?.as_str()? {
                "user" => "user",
                "assistant" => "assistant",
                _ => return None,
            };
            (role, payload.get("content")?)
        }
        AgentKind::Other(_) => return None,
    };
    let text = if let Some(single) = blocks.as_str() {
        single.to_owned()
    } else {
        let mut text = String::new();
        for block in blocks.as_array()? {
            let kind = block.get("type").and_then(Value::as_str);
            if role == "user" && matches!(kind, Some("tool_result")) {
                return None;
            }
            if matches!(
                (agent, kind),
                (AgentKind::Claude, Some("text"))
                    | (AgentKind::Codex, Some("input_text" | "output_text"))
            ) {
                let part = block.get("text")?.as_str()?;
                if role == "user" && injected(part) {
                    return None;
                }
                text.push_str(part);
            }
        }
        text
    };
    let trimmed = text.trim_start();
    if trimmed.is_empty()
        || role == "user" && injected(trimmed)
        || agent == AgentKind::Claude
            && navak_agents::claude::history::contains_harness_wrapper(&text)
    {
        return None;
    }
    let text = masked(masking, &text, 2048);
    if text.is_empty() {
        return None;
    }
    Some(Message { role, text })
}

fn injected(text: &str) -> bool {
    [
        "<environment_context>",
        "<user_instructions>",
        "# AGENTS.md instructions",
        "<system-reminder>",
        "<local-command-",
        "<command-name>",
    ]
    .iter()
    .any(|prefix| text.contains(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::{model::SessionId, paths::Paths, provider::ProviderId};
    use serde_json::json;

    #[test]
    fn private_codex_phone_history_uses_only_its_own_session_archive() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        let thread = uuid::Uuid::new_v4().to_string();
        let session_id = || SessionId(uuid::Uuid::new_v4().to_string());
        let id = session_id();
        let own = paths.responses_home(&id).join("sessions");
        let other = paths.responses_home(&session_id()).join("sessions");
        let builtin = temp.path().join("subscription/sessions");
        let cwd = temp.path().display().to_string();
        let write_rollout = |root: &Path, message: &str| {
            let day = root.join("1970/01/01");
            fs::create_dir_all(&day).unwrap();
            let file = day.join(format!("rollout-1970-01-01T01-02-03-{thread}.jsonl"));
            let header = json!({"type":"session_meta","payload":{"id":thread,"cwd":cwd,"source":"appServer"}});
            let reply = json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":message,"type":"output_text"}]}});
            fs::write(&file, format!("{header}\n{reply}\n")).unwrap();
            file
        };
        // Matching headers may legitimately exist in archives copied during a transfer.
        let foreign_file = write_rollout(&other, "other session");
        write_rollout(&builtin, "own subscription");
        let masking = Masking::detached();
        masking.learn("private-fixture-value");
        let source = Source::new(masking, None, Some(builtin)).with_provider_paths(paths);
        let mut session = PhoneHistorySource {
            class: navak_core::model::SessionClass::Interactive,
            id,
            agent: AgentKind::Codex,
            agent_session_id: Some(thread.clone()),
            cwd: cwd.clone(),
            project: cwd.clone(),
            transcript_path: None,
            created_at: 0,
            builtin: false,
            provider: Some(ProviderId::parse("p-fixture").unwrap()),
        };
        assert!(matches!(
            page(&source, &session, None, 10),
            Err(ReadError::Unavailable)
        ));
        let own_file = write_rollout(&own, "own response private-fixture-value");
        let messages = page(&source, &session, None, 10).unwrap().messages;
        assert_eq!(messages.len(), 1);
        assert!(messages[0].text.starts_with("own response "));
        assert!(!messages[0].text.contains("private-fixture-value"));
        session.transcript_path = Some(foreign_file.display().to_string());
        assert!(matches!(
            page(&source, &session, None, 10),
            Err(ReadError::Unavailable)
        ));
        session.transcript_path = Some(own_file.display().to_string());
        session.cwd.push_str("/another-project");
        assert!(matches!(
            page(&source, &session, None, 10),
            Err(ReadError::Unavailable)
        ));
    }
}

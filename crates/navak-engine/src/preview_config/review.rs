//! Re-read one session's launch file and hold its masked action for desktop review.
use std::fmt::Write as _;
use std::path::Path;
use std::sync::LazyLock;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use navak_core::model::SessionId;
use navak_core::outbox::{NewOutboxEntry, TextSource, is_outbox_key};
use navak_ipc::{
    ErrorCode, PREVIEW_CONFIG_ROWS, PreviewReviewReply, PreviewReviewRequest, RpcError,
};
use navak_preview::config::{self, AutoPort, ServerConfig, Source};
use navak_preview::{Fingerprint, PreviewMask};
use navak_store::{PREVIEW_LAUNCH_CLASS, PreviewTarget};
use sha2::{Digest as _, Sha256};

use crate::outbox::Outbox;
use crate::secrets::Masking;

static KEY: LazyLock<String> = LazyLock::new(crate::mcp::new_token);
type Tag = Hmac<Sha256>;
const MAX_CARD_BYTES: usize = 32 * 1024;

fn source_name(source: Source) -> &'static str {
    match source {
        Source::NavakToml => config::LAUNCH_TOML,
        Source::ClaudeJson => config::LAUNCH_JSON,
    }
}

fn port_mode(mode: AutoPort) -> &'static str {
    match mode {
        AutoPort::Unset => "default",
        AutoPort::Free => "free",
        AutoPort::Fixed => "fixed",
    }
}

// The store shares a grant between sessions in the same project. The process-local
// selection adds the session identity and a secret key to this stable action digest.
pub(crate) fn action_digest(
    root: &Path,
    source: Source,
    server: &ServerConfig,
) -> Option<[u8; 32]> {
    let fp = Fingerprint::of(server, root)?;
    let mut hash = Sha256::new();
    let mut add = |value: &[u8]| {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value);
    };
    add(b"skiff.preview.launch-target.v1");
    add(root.to_str()?.as_bytes());
    add(source_name(source).as_bytes());
    add(server.name.as_bytes());
    add(&fp.0);
    add(server.cwd.to_str()?.as_bytes());
    add(&server.port.to_le_bytes());
    add(port_mode(server.auto_port).as_bytes());
    add(server
        .url
        .as_ref()
        .map(|url| url.to_url())
        .unwrap_or_default()
        .as_bytes());
    add(&[u8::from(server.ready.is_some())]);
    add(server.ready.as_deref().unwrap_or_default().as_bytes());
    Some(hash.finalize().into())
}

/// The stable, non-wire target used by desktop approval and the owner's later start.
pub(crate) fn launch_target(
    root: &Path,
    source: Source,
    server: &ServerConfig,
) -> Option<PreviewTarget> {
    Some(PreviewTarget::new(
        root.to_str()?,
        &server.name,
        action_digest(root, source, server)?,
    ))
}

fn session_mac(session: &SessionId, digest: &[u8; 32]) -> Option<Tag> {
    let mut mac = Tag::new_from_slice(KEY.as_bytes()).ok()?;
    mac.update(b"skiff.preview.review.v2");
    mac.update(&(session.as_str().len() as u64).to_le_bytes());
    mac.update(session.as_str().as_bytes());
    mac.update(digest);
    Some(mac)
}

pub(super) fn selection_for_digest(session: &SessionId, digest: &[u8; 32]) -> Option<String> {
    Some(URL_SAFE_NO_PAD.encode(session_mac(session, digest)?.finalize().into_bytes()))
}

fn selection_mac(
    session: &SessionId,
    root: &Path,
    source: Source,
    server: &ServerConfig,
) -> Option<(Tag, PreviewTarget)> {
    let digest = action_digest(root, source, server)?;
    Some((
        session_mac(session, &digest)?,
        PreviewTarget::new(root.to_str()?, &server.name, digest),
    ))
}

pub(super) fn selection(
    session: &SessionId,
    root: &Path,
    source: Source,
    server: &ServerConfig,
) -> Option<String> {
    selection_for_digest(session, &action_digest(root, source, server)?)
}

fn stale() -> RpcError {
    RpcError::conflict("preview selection changed; refresh configurations")
}

fn selection_tag(selection: &str) -> Result<[u8; 32], RpcError> {
    let mut tag = [0u8; 32];
    if selection.len() != 43 || URL_SAFE_NO_PAD.decode_slice(selection, &mut tag) != Ok(32) {
        return Err(stale());
    }
    Ok(tag)
}

struct Selected {
    file: config::LaunchFile,
    index: usize,
    target: PreviewTarget,
}

fn select(session: &SessionId, root: &Path, tag: &[u8; 32]) -> Result<Selected, RpcError> {
    if !root.is_absolute() {
        return Err(stale());
    }
    let file = config::load(root).ok().flatten().ok_or_else(stale)?;
    let (index, target) = file
        .servers
        .iter()
        .take(PREVIEW_CONFIG_ROWS)
        .enumerate()
        .find_map(|(index, server)| {
            let (mac, target) = selection_mac(session, root, file.source, server)?;
            mac.verify_slice(tag).ok().map(|()| (index, target))
        })
        .ok_or_else(stale)?;
    Ok(Selected {
        file,
        index,
        target,
    })
}

pub(super) struct Launch {
    pub file: config::LaunchFile,
    pub name: String,
    pub target: PreviewTarget,
    pub digest: Fingerprint,
}

pub(super) fn selected_launch(
    session: &SessionId,
    root: &Path,
    token: &str,
) -> Result<Launch, RpcError> {
    let Selected {
        file,
        index,
        target,
    } = select(session, root, &selection_tag(token)?)?;
    let server = &file.servers[index];
    let name = server.name.clone();
    let digest = Fingerprint(target.fingerprint());
    Ok(Launch {
        file,
        name,
        target,
        digest,
    })
}

fn too_large() -> RpcError {
    RpcError::new(ErrorCode::TooLarge, "preview review exceeds the card limit")
}

fn operation_key(session: &SessionId, operation: &str) -> String {
    let mut hash = Sha256::new();
    hash.update((session.as_str().len() as u64).to_le_bytes());
    hash.update(session.as_str().as_bytes());
    hash.update(operation.as_bytes());
    format!("preview:{}", URL_SAFE_NO_PAD.encode(hash.finalize()))
}

pub(crate) async fn request(
    store: &navak_store::Store,
    outbox: &Outbox,
    request: PreviewReviewRequest,
) -> Result<PreviewReviewReply, RpcError> {
    if !is_outbox_key(&request.operation_id) {
        return Err(RpcError::bad_request("invalid preview operation id"));
    }
    let tag = selection_tag(&request.selection)?;
    let cwd = super::session_cwd(store, &request.session_id).await?;
    let masking = outbox.masking().clone();
    let (new, target) = tokio::task::spawn_blocking(move || {
        prepare(
            request.session_id,
            &cwd,
            &request.operation_id,
            &tag,
            &masking,
        )
    })
    .await
    .map_err(|_| RpcError::internal("preview review worker failed"))??;
    outbox.hold_preview(new, target).await
}

fn prepare(
    session: SessionId,
    cwd: &str,
    operation: &str,
    tag: &[u8; 32],
    masking: &Masking,
) -> Result<(NewOutboxEntry, PreviewTarget), RpcError> {
    let root = Path::new(cwd);
    let Selected {
        file,
        index,
        target,
    } = select(&session, root, tag)?;
    let server = &file.servers[index];
    let mask = masking
        .redactor()
        .ok_or_else(|| RpcError::internal("preview mask unavailable"))?;
    let text = card(file.source, server, file.project_mask(mask).as_ref())?;
    let idempotency_key = operation_key(&session, operation);
    Ok((
        NewOutboxEntry {
            session_id: session,
            class: PREVIEW_LAUNCH_CLASS.into(),
            source: TextSource::AgentFile,
            recipient: "localhost".into(),
            text,
            translation: None,
            idempotency_key,
            cwd: None,
            created_at: 0,
        },
        target,
    ))
}

/// Re-render a previously held target using the current file and current masking rules.
pub(crate) fn review_text(
    cwd: &str,
    target: &PreviewTarget,
    masking: &Masking,
) -> Result<String, RpcError> {
    let root = Path::new(cwd);
    if !root.is_absolute() {
        return Err(stale());
    }
    let file = config::load(root).ok().flatten().ok_or_else(stale)?;
    let server = file
        .servers
        .iter()
        .take(PREVIEW_CONFIG_ROWS)
        .find(|server| {
            launch_target(root, file.source, server).is_some_and(|launch| {
                let scoped = target
                    .log_scope()
                    .map_or(launch, |(run, errors)| launch.for_agent_logs(run, errors));
                scoped == *target
            })
        })
        .ok_or_else(stale)?;
    if let Some((run, errors)) = target.log_scope() {
        return Ok(log_review_text(run, errors));
    }
    let mask = masking
        .redactor()
        .ok_or_else(|| RpcError::internal("preview mask unavailable"))?;
    card(file.source, server, file.project_mask(mask).as_ref())
}

pub(super) fn log_review_text(run: uuid::Uuid, errors: bool) -> String {
    let (ru, en) = if errors {
        ("строк с ошибками", "error lines")
    } else {
        ("строк журнала", "log lines")
    };
    let lines = navak_store::PREVIEW_LOG_LINES;
    let kib = navak_store::PREVIEW_LOG_BYTES / 1024;
    format!(
        "Однократно передать агенту этой сессии до {lines} последних {ru} локального сервера из запуска {run}, суммарно до {kib} КиБ. Секреты маскируются.\nAllow one read by this session of up to {lines} recent masked {en} ({kib} KiB) from this run."
    )
}

pub(super) fn log_card(
    session: SessionId,
    target: PreviewTarget,
    index: u64,
) -> Result<NewOutboxEntry, RpcError> {
    let (run, errors) = target.log_scope().ok_or_else(stale)?;
    let idempotency_key = operation_key(&session, &format!("agent-logs:{run}:{errors}:{index}"));
    Ok(NewOutboxEntry {
        session_id: session,
        class: navak_store::PREVIEW_LOG_CLASS.into(),
        source: TextSource::AgentFile,
        recipient: target.recipient(),
        text: log_review_text(run, errors),
        translation: None,
        idempotency_key,
        cwd: None,
        created_at: 0,
    })
}

// JSON preserves empty arguments, field names and argument boundaries. Escape the additional
// Unicode controls JSON permits verbatim so that project text cannot reorder the card's labels.
fn card(source: Source, server: &ServerConfig, mask: &dyn PreviewMask) -> Result<String, RpcError> {
    let command = server.command.as_ref().ok_or_else(stale)?;
    let cwd = server.cwd.to_str().ok_or_else(stale)?;
    let url = server.url_on(server.port).to_url();
    let raw_size = command.program.len()
        + command.args.iter().map(|a| a.len() + 1).sum::<usize>()
        + server
            .env
            .iter()
            .map(|(k, v)| k.len() + v.len() + 2)
            .sum::<usize>()
        + cwd.len()
        + server.name.len()
        + url.len()
        + server.ready.as_deref().unwrap_or_default().len();
    if raw_size > MAX_CARD_BYTES {
        return Err(too_large());
    }

    let port_value = match server.auto_port {
        AutoPort::Fixed => server.port.to_string(),
        AutoPort::Free | AutoPort::Unset => "<assigned local port>".to_owned(),
    };
    let mut args = navak_preview::port::review_args(&command.args, &port_value);
    for (index, value) in command.credential_arguments() {
        let arg = &command.args[index];
        args[index] = format!("{}***", &arg[..arg.len() - value.len()]);
    }
    let field = |value: &str| mask.mask_text(value);
    let mut env: Vec<_> = server
        .env
        .iter()
        .filter(|(key, _)| !key.eq_ignore_ascii_case("PORT"))
        .map(|(key, value)| {
            let shown = field(value);
            [
                field(key),
                if navak_redact::is_secret_key(key) || shown != *value {
                    "***".into()
                } else {
                    shown
                },
            ]
        })
        .collect();
    env.push(["PORT".to_owned(), port_value]);
    let view = serde_json::json!({
        "source": source_name(source), "server": field(&server.name),
        "command": field(&command.program), "args": args.iter().map(|arg| field(arg)).collect::<Vec<_>>(),
        "cwd": field(cwd), "env": env, "port": server.port, "port_mode": port_mode(server.auto_port),
        "preferred_url": field(&url), "ready": server.ready.as_deref().map(field),
    });
    let json = serde_json::to_string_pretty(&view)
        .map_err(|_| RpcError::internal("could not format preview card"))?;
    let mut text = String::with_capacity(json.len());
    for c in json.chars() {
        if navak_skills::scan::is_hidden(c) || matches!(c, '\u{007f}'..='\u{009f}') {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(&mut text, "\\u{unit:04x}")
                    .map_err(|_| RpcError::internal("could not escape preview card"))?;
            }
        } else {
            text.push(c);
        }
    }
    if text.len() > MAX_CARD_BYTES {
        return Err(too_large());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_preview::config::ServerCommand;
    use std::path::PathBuf;

    #[test]
    fn stable_target_checks_fields_outside_the_supervisors_command_fingerprint() {
        let root = Path::new(r"C:\project");
        let source = Source::NavakToml;
        let file = config::parse_toml(
            "[[server]]\nname='web'\ncommand='fixture'\nready='ready'",
            root,
            root.join(config::LAUNCH_TOML),
        )
        .unwrap();
        let original = &file.servers[0];
        let original_fp = Fingerprint::of(original, root);
        let stable = launch_target(root, source, original).unwrap();
        assert_eq!(Some(stable), launch_target(root, source, original));
        assert_ne!(
            Some(stable),
            launch_target(root, Source::ClaudeJson, original)
        );
        let mut port = original.clone();
        port.port += 1;
        let mut mode = original.clone();
        mode.auto_port = AutoPort::Fixed;
        let mut url = original.clone();
        url.url = Some(config::LocalUrl::parse("http://localhost:3000/").unwrap());
        let mut ready = original.clone();
        ready.ready = None;
        for changed in [port, mode, url, ready] {
            assert_eq!(Fingerprint::of(&changed, root), original_fp);
            assert_ne!(launch_target(root, source, &changed), Some(stable));
        }
    }

    #[test]
    fn selection_is_stable_and_scoped_to_every_reviewed_action() {
        let root = Path::new(r"C:\project");
        let session = SessionId("s1".into());
        let mut server = ServerConfig {
            name: "web".into(),
            command: Some(ServerCommand {
                program: "fixture".into(),
                args: vec![],
            }),
            cwd: root.to_owned(),
            env: Default::default(),
            port: 3000,
            auto_port: AutoPort::Unset,
            url: None,
            ready: None,
        };
        let source = Source::NavakToml;
        let token = selection(&session, root, source, &server);
        assert!(token.is_some());
        assert_eq!(token, selection(&session, root, source, &server));
        assert_ne!(
            token,
            selection(&SessionId("s2".into()), root, source, &server)
        );
        assert_ne!(
            token,
            selection(&session, Path::new(r"C:\other"), source, &server)
        );
        assert_ne!(
            token,
            selection(&session, root, Source::ClaudeJson, &server)
        );
        server.name.push('2');
        assert_ne!(token, selection(&session, root, source, &server));
        server.name.pop();
        server.env.insert("PASSWORD".into(), "fixture".into());
        assert_ne!(token, selection(&session, root, source, &server));
        let cmd = server.command.as_mut().unwrap();
        cmd.args.push("x".repeat(MAX_CARD_BYTES));
        let mask = Masking::detached().redactor().unwrap();
        assert_eq!(
            card(source, &server, mask.as_ref()).unwrap_err().code,
            ErrorCode::TooLarge
        );
        // Even small fields can exceed the serialized budget through array boundaries or escaping.
        server.command.as_mut().unwrap().args = vec![String::new(); MAX_CARD_BYTES / 4];
        server.cwd = PathBuf::from("work");
        assert_eq!(
            card(source, &server, mask.as_ref()).unwrap_err().code,
            ErrorCode::TooLarge
        );
    }
}

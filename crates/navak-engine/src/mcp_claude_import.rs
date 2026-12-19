//! `mcp.import` with `claude_code`: the servers Claude Code (and Codex) run, brought into
//! `mcp.toml` with their scopes. The planning and merging live in `navak_mcp::claude`; this
//! is the blocking part the engine runs: read, merge, store the secrets, write the file.
//!
//! The summary carries names only. The engine registers the plan's secret values
//! before the first store write, including when a later write fails.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use hmac::{Hmac, Mac};
use navak_core::mcp::McpConfig;
use navak_ipc::{
    ErrorCode, McpImport, McpImportAction, McpImportSummary, McpImportedServer, McpNotImported,
    McpSecretName, RpcError,
};
use navak_mcp::{
    ClaudePlan, ClaudeSources, ConfigFingerprint, MergeAction, SecretSink, SecretSource,
};
use serde::Serialize;
use sha2::Sha256;

/// Configuration and fingerprint published by a completed import.
pub(crate) type Written = (McpConfig, ConfigFingerprint);

type PreviewMac = Hmac<Sha256>;

/// A separate key for this engine process keeps a token from revealing a guessable
/// digest of source credentials. Restarting the engine invalidates earlier previews.
static PREVIEW_KEY: LazyLock<String> = LazyLock::new(crate::mcp::new_token);

fn add_bytes(mac: &mut PreviewMac, bytes: &[u8]) {
    mac.update(&(bytes.len() as u64).to_be_bytes());
    mac.update(bytes);
}

fn add_json(mac: &mut PreviewMac, data: &impl Serialize) -> Result<(), RpcError> {
    let bytes = serde_json::to_vec(data)
        .map_err(|_| RpcError::internal("could not encode the import preview"))?;
    add_bytes(mac, &bytes);
    Ok(())
}

fn preview_mac(
    plan: &ClaudePlan,
    sources: &ClaudeSources,
    target: &Path,
    on_disk: &ConfigFingerprint,
    default_profile: &str,
) -> Result<PreviewMac, RpcError> {
    let mut mac = PreviewMac::new_from_slice(PREVIEW_KEY.as_bytes())
        .map_err(|_| RpcError::internal("could not initialize the import preview"))?;
    add_json(
        &mut mac,
        &(
            "navak.mcp.import.v1",
            target,
            on_disk.as_str(),
            default_profile,
            &sources.claude_json,
            &sources.claude_dir,
            &sources.codex_config,
            &sources.mcp_proxy,
            plan.servers.len(),
        ),
    )?;
    for server in &plan.servers {
        add_json(
            &mut mac,
            &(
                &server.spec,
                &server.source_name,
                &server.origin,
                server.user,
                &server.projects,
                navak_mcp::program_fingerprint(&server.spec),
                server.secrets.len(),
            ),
        )?;
        for (name, value) in &server.secrets {
            add_bytes(&mut mac, name.as_bytes());
            add_bytes(&mut mac, value.expose());
        }
    }
    Ok(mac)
}

fn decode_token(token: &str) -> Option<[u8; 32]> {
    let mut bytes = [0; 32];
    if token.len() != bytes.len() * 2 || !token.is_ascii() {
        return None;
    }
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&token[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(bytes)
}

/// Plans and, unless `dry_run`, applies an import of Claude Code's servers.
///
/// `remembered` is the fingerprint of the file the engine applied last: a file edited by
/// hand since then is refused, as an edit from a client is. Nothing is written when the
/// import brings nothing new, so a repeat leaves the file and its backup alone.
pub(crate) fn run(
    params: &McpImport,
    path: &Path,
    remembered: &ConfigFingerprint,
    store: &(impl SecretSink + SecretSource),
    default_profile: &str,
    known: &navak_redact::SharedKnown,
) -> Result<(McpImportSummary, Option<Written>), RpcError> {
    let mut sources = ClaudeSources::user_defaults();
    if let Some(claude_json) = &params.claude_json {
        sources.claude_json = Some(PathBuf::from(claude_json));
    }
    if let Some(proxy) = &params.mcp_proxy {
        sources.mcp_proxy = Some(PathBuf::from(proxy));
    }
    run_with(
        params,
        &sources,
        path,
        remembered,
        store,
        default_profile,
        known,
    )
}

/// [`run`] with the sources given.
pub(crate) fn run_with(
    params: &McpImport,
    sources: &ClaudeSources,
    path: &Path,
    remembered: &ConfigFingerprint,
    store: &(impl SecretSink + SecretSource),
    default_profile: &str,
    known: &navak_redact::SharedKnown,
) -> Result<(McpImportSummary, Option<Written>), RpcError> {
    let dry_run = params.dry_run;
    let plan = navak_mcp::plan_claude_import(sources)
        .map_err(|err| RpcError::bad_request(err.to_string()))?;
    let warnings = plan.warnings.clone();
    let (mut config, on_disk) = navak_mcp::read_config_file(path).map_err(|err| {
        RpcError::new(
            ErrorCode::Conflict,
            format!("mcp.toml must be fixed before an import ({err}); then run `navak mcp reload`"),
        )
    })?;
    if !dry_run && on_disk != *remembered {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            "mcp.toml was changed by hand since the engine read it; run `navak mcp reload` \
             first so that change is not lost",
        ));
    }
    let preview = (dry_run || params.preview_token.is_some())
        .then(|| preview_mac(&plan, sources, path, &on_disk, default_profile))
        .transpose()?;
    let merge =
        navak_mcp::merge_claude_import_with_store(plan, &mut config, default_profile, store)
            .map_err(|err| RpcError::bad_request(err.to_string()))?;

    let mut summary = McpImportSummary {
        warnings,
        profiles: merge.profiles.clone(),
        ..McpImportSummary::default()
    };
    for server in &merge.servers {
        summary.found.push(server.name.clone());
        let action = match server.action {
            MergeAction::Added => McpImportAction::Added,
            MergeAction::Renamed => McpImportAction::Renamed,
            MergeAction::Present => McpImportAction::Present,
        };
        if action == McpImportAction::Present {
            summary.skipped.push(server.name.clone());
        } else {
            summary.added.push(server.name.clone());
            for secret in &server.secrets {
                summary.secrets.push(McpSecretName {
                    server: server.name.clone(),
                    name: secret.clone(),
                });
            }
        }
        summary.servers.push(McpImportedServer {
            name: server.name.clone(),
            source_name: server.source_name.clone(),
            origin: server.origin.clone(),
            transport: server.transport.to_owned(),
            profiles: server.profiles.clone(),
            action,
            secrets: server.secrets.clone(),
        });
    }
    summary.not_imported = merge
        .not_imported
        .iter()
        .map(|skipped| McpNotImported {
            name: skipped.name.clone(),
            origin: skipped.origin.clone(),
            reason: skipped.reason.clone(),
        })
        .collect();
    if let Some(mut mac) = preview {
        // Normalize dry_run and preview_token across both calls. The merged configuration
        // and report also bind replacement names and the final profile memberships.
        add_json(&mut mac, &(&config, &summary))?;
        if let Some(expected) = params.preview_token.as_deref() {
            let matches = decode_token(expected).is_some_and(|tag| mac.verify_slice(&tag).is_ok());
            if !matches {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "the import preview changed or expired; review the list again before importing",
                ));
            }
        } else {
            summary.preview_token = Some(format!("{:x}", mac.finalize().into_bytes()));
        }
    }
    summary.dry_run = dry_run;
    if dry_run || (summary.added.is_empty() && summary.profiles.is_empty()) {
        return Ok((summary, None));
    }
    // A removed server can leave a credential under its old name. Inspect all
    // destinations before changing any of them, including on a retried import.
    for (server, name, value) in &merge.secrets {
        let previous = store.get(server, name).map_err(|_| {
            RpcError::internal(format!(
                "could not read credential {name} of server {server}"
            ))
        })?;
        if previous.is_some_and(|stored| stored.expose() != value.expose()) {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("credential {name} of server {server} already exists"),
            ));
        }
    }
    // The secrets first: a server must not start without them. A secret stored for a
    // server the file then fails to get is harmless: it is listed, and a later server of
    // that name is judged by it.
    crate::secrets::add_all(known, merge.secrets.iter().map(|(_, _, value)| value));
    for (server, name, value) in &merge.secrets {
        store.put(server, name, value).map_err(|err| {
            let message = format!(
                "could not store secret {name} of server {server}: {err}; mcp.toml was not changed"
            );
            RpcError::internal(
                known
                    .current()
                    .redact(&message, navak_redact::Lang::En)
                    .text,
            )
        })?;
    }
    let fingerprint = navak_mcp::write_config_file(path, &config, &on_disk)
        .map_err(|err| RpcError::internal(err.to_string()))?;
    Ok((summary, Some((config, fingerprint))))
}

#[cfg(test)]
mod tests {
    use navak_mcp::MemorySecrets;
    use serde_json::json;

    use super::*;

    const FAKE: &str = "fake-import-secret-91";

    fn request(dry_run: bool) -> McpImport {
        McpImport {
            dry_run,
            claude_code: true,
            ..Default::default()
        }
    }

    struct Fixture {
        dir: tempfile::TempDir,
        sources: ClaudeSources,
        known: navak_redact::SharedKnown,
        mcp_toml: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("server.exe");
        std::fs::write(&exe, "fake").unwrap();
        let claude = dir.path().join(".claude.json");
        std::fs::write(
            &claude,
            json!({"mcpServers": {
                "fs": {"command": exe.display().to_string(), "env": {"FS_TOKEN": FAKE}},
                "remote": {"type": "http", "url": "https://remote.example.test/mcp"}
            }})
            .to_string(),
        )
        .unwrap();
        let mcp_toml = dir.path().join("mcp.toml");
        Fixture {
            sources: ClaudeSources {
                claude_json: Some(claude),
                ..ClaudeSources::default()
            },
            mcp_toml,
            known: Default::default(),
            dir,
        }
    }

    #[test]
    fn an_import_should_store_secrets_back_up_the_file_and_repeat_as_nothing() {
        let fx = fixture();
        std::fs::write(&fx.mcp_toml, "").unwrap();
        let (_, before) = navak_mcp::read_config_file(&fx.mcp_toml).unwrap();
        let store = MemorySecrets::new();

        let (dry, none) = run_with(
            &request(true),
            &fx.sources,
            &fx.mcp_toml,
            &before,
            &store,
            "all",
            &fx.known,
        )
        .unwrap();
        assert!(none.is_none() && store.names().is_empty());
        assert!(fx.known.is_empty());
        assert_eq!(std::fs::read_to_string(&fx.mcp_toml).unwrap(), "");

        let confirm = McpImport {
            preview_token: Some(dry.preview_token.clone().unwrap()),
            ..request(false)
        };
        let (summary, written) = run_with(
            &confirm,
            &fx.sources,
            &fx.mcp_toml,
            &before,
            &store,
            "all",
            &fx.known,
        )
        .unwrap();
        let (_, fingerprint) = written.unwrap();
        assert_eq!(dry.servers.len(), summary.servers.len());
        assert_eq!(summary.added.len(), 1);
        assert_eq!(summary.not_imported[0].name, "remote");
        let fs = navak_core::mcp::ServerName::new("fs").unwrap();
        assert_eq!(
            store.get(&fs, "FS_TOKEN").unwrap().unwrap().expose_str(),
            Some(FAKE)
        );
        assert!(fx.known.current().matches(FAKE));
        let text = std::fs::read_to_string(&fx.mcp_toml).unwrap();
        assert!(text.contains("FS_TOKEN") && !text.contains(FAKE));
        assert!(!serde_json::to_string(&summary).unwrap().contains(FAKE));
        assert!(navak_mcp::backup_path(&fx.mcp_toml).exists());

        let (again, nothing) = run_with(
            &request(false),
            &fx.sources,
            &fx.mcp_toml,
            &fingerprint,
            &store,
            "all",
            &fx.known,
        )
        .unwrap();
        assert!(nothing.is_none());
        assert!(again.added.is_empty() && again.skipped.len() == 1);
        assert_eq!(again.servers[0].action, McpImportAction::Present);
        drop(fx.dir);
    }

    #[test]
    fn an_import_over_a_hand_edit_should_be_refused() {
        let fx = fixture();
        std::fs::write(&fx.mcp_toml, "# by hand\n").unwrap();
        let store = MemorySecrets::new();
        let err = run_with(
            &request(false),
            &fx.sources,
            &fx.mcp_toml,
            &ConfigFingerprint::absent(),
            &store,
            "all",
            &fx.known,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert!(store.names().is_empty());
        assert_eq!(
            std::fs::read_to_string(&fx.mcp_toml).unwrap(),
            "# by hand\n"
        );
    }

    #[test]
    fn import_keeps_a_preexisting_credential() {
        let fx = fixture();
        let store = MemorySecrets::new();
        let name = navak_core::mcp::ServerName::new("fs").unwrap();
        store.insert(name.clone(), "FS_TOKEN", "old-test-value");
        let result = run_with(
            &request(false),
            &fx.sources,
            &fx.mcp_toml,
            &ConfigFingerprint::absent(),
            &store,
            "all",
            &fx.known,
        );
        assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
        assert!(!fx.mcp_toml.exists());
        assert_eq!(
            store.get(&name, "FS_TOKEN").unwrap().unwrap().expose_str(),
            Some("old-test-value")
        );
    }

    #[test]
    fn confirmation_should_refuse_a_changed_secret_command_executable_or_profile_before_writing() {
        let fx = fixture();
        let store = MemorySecrets::new();
        let before = ConfigFingerprint::absent();
        let source = fx.sources.claude_json.as_ref().unwrap();
        let original = std::fs::read_to_string(source).unwrap();
        let program = fx.dir.path().join("server.exe");
        let (preview, _) = run_with(
            &request(true),
            &fx.sources,
            &fx.mcp_toml,
            &before,
            &store,
            "all",
            &fx.known,
        )
        .unwrap();
        assert!(!serde_json::to_string(&preview).unwrap().contains(FAKE));
        let confirm = McpImport {
            preview_token: Some(preview.preview_token.unwrap()),
            ..request(false)
        };
        let stale = |profile| {
            let err = run_with(
                &confirm,
                &fx.sources,
                &fx.mcp_toml,
                &before,
                &store,
                profile,
                &fx.known,
            )
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::Conflict);
            assert!(store.names().is_empty());
            assert!(!fx.mcp_toml.exists());
        };

        std::fs::write(source, original.replace(FAKE, "another-fake-value")).unwrap();
        stale("all");
        let mut changed = serde_json::from_str::<serde_json::Value>(&original).unwrap();
        changed["mcpServers"]["fs"]["args"] = json!(["--changed"]);
        std::fs::write(source, changed.to_string()).unwrap();
        stale("all");
        std::fs::write(source, original).unwrap();
        std::fs::write(&program, "changed fake executable").unwrap();
        stale("all");
        std::fs::write(&program, "fake").unwrap();
        stale("other");
    }
}

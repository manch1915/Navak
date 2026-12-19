//! Read-only, masked projection of a selected session's project launch file.
pub(crate) mod browser;
pub(crate) mod review;
pub(crate) mod runtime;

use navak_core::model::SessionId;
use navak_ipc::{
    PREVIEW_CONFIG_ROWS, PREVIEW_NAME_CHARS, PreviewConfigReply as Reply, PreviewEntry,
    PreviewIssue as Issue, PreviewProblem as Problem, PreviewSource, RpcError,
};
use navak_preview::PreviewMask;
use navak_preview::config::{self, ConfigError, InvalidReason, Source};
use std::path::Path;

use crate::handler::{EngineHandler, store_error};
use crate::secrets::Masking;

pub(crate) async fn read(engine: &EngineHandler, session_id: SessionId) -> Result<Reply, RpcError> {
    let cwd = session_cwd(&engine.store, &session_id).await?;
    let masking = engine.outbox.masking().clone();
    tokio::task::spawn_blocking(move || read_project(Path::new(&cwd), &session_id, &masking))
        .await
        .map_err(|_| RpcError::internal("preview worker failed"))
}

async fn session_cwd(store: &navak_store::Store, id: &SessionId) -> Result<String, RpcError> {
    let id = id.clone();
    store
        .call(move |db| db.session(&id))
        .await
        .map(|session| session.cwd)
        .map_err(|err| RpcError::new(store_error(err).code, "preview session unavailable"))
}

fn read_project(root: &Path, session: &SessionId, masking: &Masking) -> Reply {
    let unreadable = Reply::Problem {
        code: Problem::Unreadable,
    };
    if !root.is_absolute() {
        return unreadable;
    }
    let file = match config::load(root) {
        Ok(Some(file)) => file,
        Ok(None) => return Reply::Missing,
        Err(error) => {
            return Reply::Problem {
                code: match error {
                    ConfigError::Syntax { .. } => Problem::Syntax,
                    ConfigError::TooLarge { .. } => Problem::TooLarge,
                    _ => Problem::Unreadable,
                },
            };
        }
    };
    let Some(redactor) = masking.redactor() else {
        return unreadable;
    };
    // A project key can also appear in a display name. Keep these values local
    // to this read; the engine's shared known-secret set belongs to the owner.
    let redactor = file.project_mask(redactor);
    let name = |name: &str| display_name(name, redactor.as_ref());
    let source = match file.source {
        Source::NavakToml => PreviewSource::NavakToml,
        Source::ClaudeJson => PreviewSource::ClaudeJson,
    };
    let truncated = file.servers.len() + file.invalid.len() > PREVIEW_CONFIG_ROWS;
    let valid = file.servers.into_iter().map(|entry| PreviewEntry::Server {
        name: name(&entry.name),
        port: entry.port,
        selection: review::selection(session, root, file.source, &entry),
    });
    let invalid = file.invalid.into_iter().map(|entry| PreviewEntry::Invalid {
        name: name(&entry.server),
        issue: issue(&entry.reason),
    });
    Reply::Found {
        source,
        entries: valid.chain(invalid).take(PREVIEW_CONFIG_ROWS).collect(),
        truncated,
    }
}

fn display_name(name: &str, redactor: &dyn PreviewMask) -> String {
    let text = redactor.mask_text(name);
    let unsafe_character = |c: char| {
        c.is_control()
            || matches!(c, '/' | '\\' | '\u{061c}' | '\u{200e}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if text.chars().any(unsafe_character) {
        return "…".into();
    }
    text.chars().take(PREVIEW_NAME_CHARS).collect()
}

fn issue(reason: &InvalidReason) -> Issue {
    match reason {
        InvalidReason::NoName | InvalidReason::DuplicateName => Issue::Name,
        InvalidReason::NothingToRun
        | InvalidReason::BadProgram
        | InvalidReason::BadArgument { .. } => Issue::Command,
        InvalidReason::BadPort { .. } => Issue::Port,
        InvalidReason::CwdOutsideProject { .. } => Issue::Directory,
        InvalidReason::BadEnv { .. } => Issue::Environment,
        InvalidReason::Url { .. } | InvalidReason::UrlPortMismatch { .. } => Issue::Address,
        InvalidReason::BadReadyPattern { .. } => Issue::Readiness,
        _ => Issue::Invalid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read_fixture(root: &Path, masking: &Masking) -> Reply {
        read_project(root, &SessionId("preview-fixture".into()), masking)
    }

    #[test]
    fn preview_limits_and_masks_before_truncation_and_omits_private_fields() {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::create_dir(fixture.path().join(".claude")).unwrap();
        let secret = "fixture-known-private-marker";
        let masking = Masking::detached();
        masking.known().add([secret]);
        let mut entries = vec![json!({
            "name":format!("{}{}", "x".repeat(74), secret), "runtimeExecutable":"private-command",
            "runtimeArgs":["private-argument"],"env":{"API_TOKEN":"private-value"},"port":4242,
        })];
        entries.push(json!({"name":"web private-value", "runtimeExecutable":"fixture"}));
        for n in 1..=PREVIEW_CONFIG_ROWS {
            entries.push(json!({"name":format!("row{n}"), "runtimeExecutable":"private-command"}));
        }
        let file = fixture.path().join(config::LAUNCH_JSON);
        std::fs::write(&file, json!({"configurations":entries}).to_string()).unwrap();
        let reply = read_fixture(fixture.path(), &masking);
        let wire = serde_json::to_string(&reply).unwrap();
        for private in [
            "fixture-",
            "private-command",
            "private-argument",
            "API_TOKEN",
            "private-value",
            "launch.json",
        ] {
            assert!(!wire.contains(private));
        }
        let Reply::Found {
            source: PreviewSource::ClaudeJson,
            entries,
            truncated: true,
        } = reply
        else {
            panic!("expected capped list");
        };
        assert_eq!(entries.len(), PREVIEW_CONFIG_ROWS);
        assert!(
            matches!(&entries[0], PreviewEntry::Server { name, port:4242, .. } if name.chars().count() <= PREVIEW_NAME_CHARS)
        );

        std::fs::write(&file,json!({"configurations":[{"name":secret,"url":"https://private-address.internal/private-url"}]}).to_string()).unwrap();
        let invalid = read_fixture(fixture.path(), &masking);
        let wire = serde_json::to_string(&invalid).unwrap();
        assert!(
            !wire.contains(secret)
                && !wire.contains("private-address")
                && !wire.contains("private-url")
        );
        assert!(
            matches!(invalid, Reply::Found {entries,..} if matches!(entries.as_slice(),[PreviewEntry::Invalid{issue:Issue::Address,..}]))
        );

        std::fs::write(file, "{ private-parser-input").unwrap();
        assert_eq!(
            read_fixture(fixture.path(), &masking),
            Reply::Problem {
                code: Problem::Syntax
            }
        );
    }

    #[test]
    fn a_rejected_entry_still_masks_its_values_in_every_display_name() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join(".navak")).unwrap();
        let file = project.path().join(config::LAUNCH_TOML);
        std::fs::write(
            &file,
            r#"
            [[server]]
            name = "broken private-fixture-marker"
            port = 0
            command = "fixture"
            env = { API_TOKEN = "private-fixture-marker", PASSWORD = "x9x" }
            [[server]]
            name = "active private-fixture-marker"
            command = "fixture"
            [[server]]
            name = "legacy x9x"
            command = "fixture"
        "#,
        )
        .unwrap();
        let masking = Masking::detached();
        let launch = config::load(project.path()).unwrap().unwrap();
        for _ in 0..2 {
            let scoped = launch.project_mask(masking.redactor().unwrap());
            assert!(
                !scoped
                    .mask_text("private-fixture-marker")
                    .contains("fixture")
            );
            assert!(!scoped.mask_text("legacy x9x").contains("x9x"));
        }
        let reply = read_fixture(project.path(), &masking);
        let shown = format!("{reply:?}");
        assert!(!shown.contains("private-fixture-marker") && !shown.contains("x9x"));
        assert!(
            matches!(reply, Reply::Found { entries, .. } if entries.len() == 3
            && matches!(&entries[2], PreviewEntry::Invalid { issue: Issue::Port, .. }))
        );
    }

    #[test]
    fn a_project_junction_cannot_read_an_external_config() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(
            outside.path().join("launch.toml"),
            "[[server]]\nname = 'external'\ncommand = 'fixture'",
        )
        .unwrap();
        navak_win::junction::create(&project.path().join(".navak"), outside.path()).unwrap();
        assert_eq!(
            read_fixture(project.path(), &Masking::detached()),
            Reply::Problem {
                code: Problem::Unreadable
            }
        );
    }
}

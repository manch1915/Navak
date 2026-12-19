//! Add the installed local reader to the strict configuration of a single Claude session.
use navak_sessions::DesktopMcp;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

#[derive(Deserialize)]
struct Declared {
    #[serde(rename = "mcpServers")]
    servers: BTreeMap<String, serde::de::IgnoredAny>,
}

/// Only names from the explicitly supplied configurations are needed. If their names
/// cannot be determined, the agent keeps exactly the MCP configurations it requested.
fn extra_names(extras: &[String], cwd: &Path) -> Option<BTreeSet<String>> {
    let mut remaining = 1024 * 1024usize;
    let mut names = BTreeSet::new();
    for value in extras {
        let declared: Declared = if value.trim_start().starts_with('{') {
            remaining = remaining.checked_sub(value.len())?;
            serde_json::from_str(value).ok()?
        } else {
            let path = cwd.join(value);
            if !std::fs::metadata(&path).ok()?.is_file() {
                return None;
            }
            let file = std::fs::File::open(path).ok()?;
            let mut bytes = Vec::new();
            file.take(remaining as u64 + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            remaining = remaining.checked_sub(bytes.len())?;
            serde_json::from_slice(&bytes).ok()?
        };
        names.extend(declared.servers.into_keys());
    }
    Some(names)
}

pub(super) fn add_to_claude(
    config: &mut Value,
    desktop: &DesktopMcp,
    extras: &[String],
    cwd: &Path,
) {
    let Some(mut taken) = extra_names(extras, cwd) else {
        return;
    };
    let Some(servers) = config.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return;
    };
    taken.extend(servers.keys().cloned());
    servers.insert(desktop.available_name("", &taken), desktop.descriptor());
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::{mcp::ServerName, model::SessionId};
    use serde_json::json;

    #[test]
    fn strict_configs_keep_existing_names_and_only_get_the_session_reader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("extra.json");
        let contents = br#"{"mcpServers":{"desktop-2":{"command":"user-service"}}}"#;
        std::fs::write(&path, contents).unwrap();
        let existing = json!({"desktop":{"url":"https://example.invalid"}});
        let mut config = json!({"mcpServers":existing});
        let desktop = DesktopMcp::new(
            ServerName::new("desktop").unwrap(),
            "navak.exe".into(),
            SessionId("fixture".into()),
            "fixture-pipe".into(),
        );
        let extras = vec![
            "extra.json".into(),
            r#"{"mcpServers":{"desktop-3":{}}}"#.into(),
        ];
        add_to_claude(&mut config, &desktop, &extras, dir.path());
        assert_eq!(config["mcpServers"]["desktop"], existing["desktop"]);
        assert_eq!(config["mcpServers"]["desktop-4"], desktop.descriptor());
        assert_eq!(std::fs::read(&path).unwrap(), contents);
        let before = config.clone();
        add_to_claude(&mut config, &desktop, &["missing.json".into()], dir.path());
        assert_eq!(config, before);
    }
}

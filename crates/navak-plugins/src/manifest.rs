//! The plugin manifest, `plugin.toml`: who made the plugin, what it adds and what it asks for.
//!
//! Unknown fields are refused rather than ignored: a manifest from a newer format may ask for
//! a permission this version does not know, and must not install as if it asked for nothing.
//!
//! ```toml
//! format = 1
//! id = "word-count"
//! name = "Word count"
//! version = "0.1.0"
//! publisher = "acme"
//! api = "0.1.0"
//! description = "Counts words in the session"
//!
//! [[commands]]
//! id = "count"
//! title = "Count words"
//!
//! [[panels]]
//! id = "stats"
//! title = "Statistics"
//!
//! [[tool_cards]]
//! tool = "Bash"
//!
//! [permissions]
//! storage = true
//! read_session = true
//! http_hosts = ["api.example.com"]
//!
//! [limits]
//! memory_mib = 32
//! call_timeout_ms = 1000
//! ```

use std::collections::HashSet;

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::publishers::{PublisherId, is_valid_id};
use crate::runtime::{HARD_CALL_TIMEOUT, HARD_MEMORY_BYTES};

/// The manifest file at the top of a package.
pub const MANIFEST_FILE: &str = "plugin.toml";
/// The component file at the top of a package.
pub const WASM_FILE: &str = "plugin.wasm";
/// The only manifest format this crate reads.
pub const MANIFEST_FORMAT: u32 = 1;
/// The version of the WIT package `navak:plugin` this crate describes.
pub const API_VERSION: Version = Version::new(0, 1, 0);
/// Largest manifest accepted.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;

const MAX_NAME_CHARS: usize = 64;
const MAX_TITLE_CHARS: usize = 80;
const MAX_DESCRIPTION_CHARS: usize = 500;
const MAX_COMMANDS: usize = 64;
const MAX_PANELS: usize = 16;
const MAX_TOOL_CARDS: usize = 64;
const MAX_HTTP_HOSTS: usize = 16;
const MAX_TOOL_CHARS: usize = 128;
const MAX_KEYBINDING_CHARS: usize = 40;

/// A command the plugin adds to the command palette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandDecl {
    /// Id, unique within the plugin (same rule as a plugin id).
    pub id: String,
    /// What the palette shows.
    pub title: String,
    /// A suggested key binding (`ctrl-alt-w`); the owner may change or drop it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keybinding: Option<String>,
}

/// A side panel the plugin draws as a declarative tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelDecl {
    /// Id, unique within the plugin.
    pub id: String,
    /// The panel title.
    pub title: String,
}

/// A tool whose calls the plugin draws as a card in the feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCardDecl {
    /// The exact tool name as the agent reports it (`Bash`, `mcp__server__tool`).
    pub tool: String,
}

/// What the plugin may reach through the host. Everything is off unless asked for, and the
/// owner sees the list before turning the plugin on.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Permissions {
    /// Its own key-value storage.
    pub storage: bool,
    /// Read the feed and metadata of a session.
    pub read_session: bool,
    /// Queue a message into a session, as the person would.
    pub send_to_session: bool,
    /// Propose an outside action; it runs only after confirmation in the outbox.
    pub outbox_propose: bool,
    /// Hosts the plugin may fetch from over HTTPS, through the engine. Exact names only.
    pub http_hosts: Vec<String>,
}

impl Permissions {
    /// Whether `self` asks for nothing beyond `granted`.
    pub fn is_within(&self, granted: &Permissions) -> bool {
        (!self.storage || granted.storage)
            && (!self.read_session || granted.read_session)
            && (!self.send_to_session || granted.send_to_session)
            && (!self.outbox_propose || granted.outbox_propose)
            && self
                .http_hosts
                .iter()
                .all(|h| granted.http_hosts.iter().any(|g| g == h))
    }

    /// Whether the private installed host implements all the requested imports.
    pub fn supported_by_installed_host(&self) -> bool {
        self.installed_host_version().is_some()
    }

    /// Private engine/host wire version for this signed permission set.
    /// An unsupported capability prevents the installation from running.
    pub fn installed_host_version(&self) -> Option<u8> {
        let Self {
            storage,
            read_session,
            send_to_session,
            http_hosts,
            outbox_propose,
        } = self;
        if *outbox_propose {
            Some(7)
        } else if !http_hosts.is_empty() {
            Some(6)
        } else if *send_to_session {
            Some(5)
        } else if *read_session {
            Some(4)
        } else if *storage {
            Some(2)
        } else {
            Some(1)
        }
    }

    /// Whether nothing is asked for.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Limits the plugin asks for; the host never grants more than its own ceilings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RequestedLimits {
    /// Linear memory, in MiB.
    pub memory_mib: u32,
    /// Time for one call, in milliseconds.
    pub call_timeout_ms: u32,
}

impl Default for RequestedLimits {
    fn default() -> Self {
        Self {
            memory_mib: 16,
            call_timeout_ms: 500,
        }
    }
}

/// A parsed and checked `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Always [`MANIFEST_FORMAT`].
    pub format: u32,
    /// Plugin id: 2 to 64 characters, lowercase letters, digits and `-`. Also the folder name.
    pub id: String,
    /// The name people see.
    pub name: String,
    /// The plugin version.
    pub version: Version,
    /// The publisher whose key signs the package.
    pub publisher: PublisherId,
    /// The WIT version the component was built against; must be compatible with
    /// [`API_VERSION`].
    pub api: Version,
    /// One or two sentences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Palette commands.
    #[serde(default)]
    pub commands: Vec<CommandDecl>,
    /// Panels.
    #[serde(default)]
    pub panels: Vec<PanelDecl>,
    /// Tool cards.
    #[serde(default)]
    pub tool_cards: Vec<ToolCardDecl>,
    /// What it may reach.
    #[serde(default)]
    pub permissions: Permissions,
    /// Limits it asks for.
    #[serde(default)]
    pub limits: RequestedLimits,
}

impl Manifest {
    /// Whether the manifest declares the command `id`.
    pub fn has_command(&self, id: &str) -> bool {
        self.commands.iter().any(|c| c.id == id)
    }

    /// Whether the manifest declares the panel `id`.
    pub fn has_panel(&self, id: &str) -> bool {
        self.panels.iter().any(|p| p.id == id)
    }

    /// Whether the manifest declares a card for `tool`.
    pub fn has_tool_card(&self, tool: &str) -> bool {
        self.tool_cards.iter().any(|t| t.tool == tool)
    }
}

/// Why a manifest was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ManifestError {
    /// Larger than [`MAX_MANIFEST_BYTES`].
    #[error("manifest is larger than {MAX_MANIFEST_BYTES} bytes")]
    TooLarge,
    /// Not UTF-8 or not TOML of the expected shape (unknown fields included).
    #[error("manifest format: {0}")]
    Format(String),
    /// A format this crate does not read.
    #[error("manifest format {0} is not supported")]
    UnsupportedFormat(u32),
    /// Built for a plugin interface this host does not offer.
    #[error("plugin needs interface {found}, this version offers {API_VERSION}")]
    IncompatibleApi {
        /// What the manifest asks for.
        found: Version,
    },
    /// A field breaks a rule.
    #[error("manifest field {field}: {reason}")]
    Invalid {
        /// The field.
        field: &'static str,
        /// The rule.
        reason: String,
    },
}

fn invalid(field: &'static str, reason: impl Into<String>) -> ManifestError {
    ManifestError::Invalid {
        field,
        reason: reason.into(),
    }
}

/// Parses and checks a manifest.
///
/// # Errors
/// [`ManifestError`] for the first rule broken.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, ManifestError> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|e| ManifestError::Format(e.to_string()))?;
    let manifest: Manifest =
        toml::from_str(text).map_err(|e| ManifestError::Format(e.to_string()))?;
    check(&manifest)?;
    Ok(manifest)
}

fn check(m: &Manifest) -> Result<(), ManifestError> {
    if m.format != MANIFEST_FORMAT {
        return Err(ManifestError::UnsupportedFormat(m.format));
    }
    if !api_compatible(&m.api) {
        return Err(ManifestError::IncompatibleApi {
            found: m.api.clone(),
        });
    }
    if !is_valid_id(&m.id) {
        return Err(invalid(
            "id",
            "2 to 64 of a-z, 0-9 and -, starting with a letter",
        ));
    }
    check_text("name", &m.name, MAX_NAME_CHARS)?;
    if let Some(d) = &m.description {
        check_text("description", d, MAX_DESCRIPTION_CHARS)?;
    }
    check_count("commands", m.commands.len(), MAX_COMMANDS)?;
    check_count("panels", m.panels.len(), MAX_PANELS)?;
    check_count("tool_cards", m.tool_cards.len(), MAX_TOOL_CARDS)?;
    let mut seen = HashSet::new();
    for c in &m.commands {
        check_local_id("commands.id", &c.id, &mut seen)?;
        check_text("commands.title", &c.title, MAX_TITLE_CHARS)?;
        if let Some(k) = &c.keybinding {
            check_keybinding(k)?;
        }
    }
    let mut seen = HashSet::new();
    for p in &m.panels {
        check_local_id("panels.id", &p.id, &mut seen)?;
        check_text("panels.title", &p.title, MAX_TITLE_CHARS)?;
    }
    let mut seen = HashSet::new();
    for t in &m.tool_cards {
        let ok = !t.tool.is_empty()
            && t.tool.chars().count() <= MAX_TOOL_CHARS
            && t.tool
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'));
        if !ok {
            return Err(invalid(
                "tool_cards.tool",
                format!("{:?} is not a tool name", t.tool),
            ));
        }
        if !seen.insert(t.tool.as_str()) {
            return Err(invalid(
                "tool_cards.tool",
                format!("{} is listed twice", t.tool),
            ));
        }
    }
    check_count(
        "permissions.http_hosts",
        m.permissions.http_hosts.len(),
        MAX_HTTP_HOSTS,
    )?;
    let mut seen = HashSet::new();
    for host in &m.permissions.http_hosts {
        if !is_valid_host(host) {
            return Err(invalid(
                "permissions.http_hosts",
                format!("{host:?} is not an exact host name"),
            ));
        }
        if !seen.insert(host.as_str()) {
            return Err(invalid(
                "permissions.http_hosts",
                format!("{host} is listed twice"),
            ));
        }
    }
    let max_mib = HARD_MEMORY_BYTES / (1024 * 1024);
    if m.limits.memory_mib == 0 || u64::from(m.limits.memory_mib) > max_mib {
        return Err(invalid("limits.memory_mib", format!("1 to {max_mib}")));
    }
    let max_ms = HARD_CALL_TIMEOUT.as_millis();
    if m.limits.call_timeout_ms == 0 || u128::from(m.limits.call_timeout_ms) > max_ms {
        return Err(invalid("limits.call_timeout_ms", format!("1 to {max_ms}")));
    }
    Ok(())
}

/// Same major version, and for 0.x the same minor too (semver for unstable interfaces); a
/// plugin built against a newer minor or patch than the host is refused.
fn api_compatible(api: &Version) -> bool {
    if !api.pre.is_empty() {
        return false;
    }
    let same_line = if API_VERSION.major == 0 {
        api.major == 0 && api.minor == API_VERSION.minor
    } else {
        api.major == API_VERSION.major
    };
    same_line && (api.minor, api.patch) <= (API_VERSION.minor, API_VERSION.patch)
}

fn check_text(field: &'static str, text: &str, max_chars: usize) -> Result<(), ManifestError> {
    if text.trim().is_empty() {
        return Err(invalid(field, "empty"));
    }
    if text.chars().count() > max_chars {
        return Err(invalid(
            field,
            format!("longer than {max_chars} characters"),
        ));
    }
    // Bidirectional overrides and other format characters can make a title read as
    // something else in the palette.
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'))
    {
        return Err(invalid(field, "control or direction characters"));
    }
    Ok(())
}

fn check_count(field: &'static str, count: usize, max: usize) -> Result<(), ManifestError> {
    if count > max {
        return Err(invalid(field, format!("{count} entries, at most {max}")));
    }
    Ok(())
}

fn check_local_id<'a>(
    field: &'static str,
    id: &'a str,
    seen: &mut HashSet<&'a str>,
) -> Result<(), ManifestError> {
    if !is_valid_id(id) {
        return Err(invalid(field, format!("{id:?} is not a valid id")));
    }
    if !seen.insert(id) {
        return Err(invalid(field, format!("{id} is listed twice")));
    }
    Ok(())
}

fn check_keybinding(k: &str) -> Result<(), ManifestError> {
    let ok = !k.is_empty()
        && k.len() <= MAX_KEYBINDING_CHARS
        && k.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | ' '));
    if ok {
        Ok(())
    } else {
        Err(invalid(
            "commands.keybinding",
            format!("{k:?} is not a key binding"),
        ))
    }
}

/// An exact DNS name: no scheme, port, path, wildcard or IP-literal brackets.
fn is_valid_host(host: &str) -> bool {
    host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_wire_covers_the_exact_signed_permissions() {
        let mut rights = Permissions::default();
        assert_eq!(rights.installed_host_version(), Some(1));
        rights.storage = true;
        assert_eq!(rights.installed_host_version(), Some(2));
        rights.read_session = true;
        assert_eq!(rights.installed_host_version(), Some(4));
        rights.send_to_session = true;
        assert_eq!(rights.installed_host_version(), Some(5));
        rights.http_hosts.push("api.example.test".into());
        assert_eq!(rights.installed_host_version(), Some(6));
        rights.outbox_propose = true;
        assert_eq!(rights.installed_host_version(), Some(7));
    }

    const FULL: &str = r#"
format = 1
id = "word-count"
name = "Word count"
version = "0.1.0"
publisher = "acme"
api = "0.1.0"
description = "Counts words"

[[commands]]
id = "count"
title = "Count words"
keybinding = "ctrl-alt-w"

[[panels]]
id = "stats"
title = "Statistics"

[[tool_cards]]
tool = "mcp__files__read"

[permissions]
storage = true
read_session = true
http_hosts = ["api.example.com"]

[limits]
memory_mib = 64
call_timeout_ms = 2000
"#;

    fn with(replace: &str, by: &str) -> Result<Manifest, ManifestError> {
        assert!(FULL.contains(replace), "{replace}");
        parse_manifest(FULL.replacen(replace, by, 1).as_bytes())
    }

    #[test]
    fn a_full_manifest_parses() {
        let m = parse_manifest(FULL.as_bytes()).unwrap();
        assert_eq!(m.id, "word-count");
        assert_eq!(m.publisher.as_str(), "acme");
        assert!(m.has_command("count") && !m.has_command("other"));
        assert!(m.has_panel("stats"));
        assert!(m.has_tool_card("mcp__files__read"));
        assert!(m.permissions.storage && !m.permissions.send_to_session);
        assert_eq!(m.limits.memory_mib, 64);
    }

    #[test]
    fn a_minimal_manifest_asks_for_nothing() {
        let m = parse_manifest(
            br#"format = 1
id = "hi"
name = "Hi"
version = "1.0.0"
publisher = "acme"
api = "0.1.0"
"#,
        )
        .unwrap();
        assert!(m.permissions.is_empty());
        assert!(m.commands.is_empty() && m.panels.is_empty() && m.tool_cards.is_empty());
        assert_eq!(m.limits, RequestedLimits::default());
    }

    #[test]
    fn unknown_fields_are_refused() {
        assert!(matches!(
            with("storage = true", "storage = true\nprocess_exec = true"),
            Err(ManifestError::Format(_))
        ));
        assert!(matches!(
            with("format = 1", "format = 1\nentry = \"x\""),
            Err(ManifestError::Format(_))
        ));
    }

    #[test]
    fn broken_rules_are_refused() {
        let cases = [
            ("format = 1", "format = 2"),
            ("api = \"0.1.0\"", "api = \"0.2.0\""),
            ("api = \"0.1.0\"", "api = \"1.0.0\""),
            ("api = \"0.1.0\"", "api = \"0.1.0-rc.1\""),
            ("id = \"word-count\"", "id = \"../x\""),
            ("id = \"word-count\"", "id = \"Word\""),
            ("name = \"Word count\"", "name = \" \""),
            ("name = \"Word count\"", "name = \"evil\u{202E}txt\""),
            ("publisher = \"acme\"", "publisher = \"ACME\""),
            ("version = \"0.1.0\"", "version = \"one\""),
            ("id = \"count\"", "id = \"Count Words\""),
            (
                "keybinding = \"ctrl-alt-w\"",
                "keybinding = \"ctrl+<script>\"",
            ),
            ("tool = \"mcp__files__read\"", "tool = \"a b\""),
            ("[\"api.example.com\"]", "[\"*.example.com\"]"),
            ("[\"api.example.com\"]", "[\"https://api.example.com\"]"),
            ("[\"api.example.com\"]", "[\"api.example.com:8080\"]"),
            (
                "[\"api.example.com\"]",
                "[\"api.example.com\", \"api.example.com\"]",
            ),
            ("memory_mib = 64", "memory_mib = 65"),
            ("memory_mib = 64", "memory_mib = 0"),
            ("call_timeout_ms = 2000", "call_timeout_ms = 2001"),
        ];
        for (from, to) in cases {
            assert!(with(from, to).is_err(), "{to} passed");
        }
        let twice = FULL.replace(
            "[[panels]]",
            "[[commands]]\nid = \"count\"\ntitle = \"Again\"\n\n[[panels]]",
        );
        assert!(parse_manifest(twice.as_bytes()).is_err());
    }

    #[test]
    fn size_and_encoding_are_checked_first() {
        assert_eq!(
            parse_manifest(&vec![b' '; MAX_MANIFEST_BYTES + 1]),
            Err(ManifestError::TooLarge)
        );
        assert!(matches!(
            parse_manifest(&[0xff, 0xfe]),
            Err(ManifestError::Format(_))
        ));
    }

    #[test]
    fn permissions_compare_against_a_grant() {
        let asked = Permissions {
            storage: true,
            http_hosts: vec!["a.example.com".into()],
            ..Permissions::default()
        };
        let mut granted = asked.clone();
        assert!(asked.is_within(&granted));
        granted.http_hosts.clear();
        assert!(!asked.is_within(&granted));
        assert!(Permissions::default().is_within(&Permissions::default()));
    }
}

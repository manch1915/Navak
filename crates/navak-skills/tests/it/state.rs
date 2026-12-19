//! Switching skills with the agents' own settings keys, keeping everything else.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use navak_skills::Error;
use navak_skills::state::{
    ClaudeSkillState, CodexSelector, claude_effective_state, claude_overrides, codex_is_enabled,
    codex_rules, read_snapshot, set_claude_override, set_codex_enabled, write_atomic,
};
use serde_json::Value;

/// Fully expanded, as Claude Code writes its settings; 4 spaces and CRLF to show that both
/// survive.
const CLAUDE_SETTINGS: &str = "{\r\n    \"model\": \"opus\",\r\n    \"permissions\": {\r\n        \"allow\": [\r\n            \"Bash(git status)\"\r\n        ]\r\n    },\r\n    \"zeta\": 1,\r\n    \"alpha\": 2\r\n}\r\n";

#[test]
fn claude_compact_arrays_keep_values() {
    // A hand-written one-line array is expanded; its values stay.
    let text = "{\n  \"allow\": [\"a\", \"b\"]\n}\n";
    let off = set_claude_override(text, "x", ClaudeSkillState::Off).unwrap();
    let on = set_claude_override(&off, "x", ClaudeSkillState::On).unwrap();
    let a: Value = serde_json::from_str(text).unwrap();
    let b: Value = serde_json::from_str(&on).unwrap();
    assert_eq!(a, b);
}

#[test]
fn claude_off_and_back_on_keeps_other_keys() {
    let off = set_claude_override(CLAUDE_SETTINGS, "pdf", ClaudeSkillState::Off).unwrap();
    assert!(
        off.contains("\r\n    \"skillOverrides\": {\r\n        \"pdf\": \"off\"\r\n    }"),
        "{off}"
    );
    let v: Value = serde_json::from_str(&off).unwrap();
    assert_eq!(v["model"], "opus");
    assert_eq!(v["permissions"]["allow"][0], "Bash(git status)");
    // Key order is kept: zeta stays before alpha.
    assert!(off.find("zeta").unwrap() < off.find("alpha").unwrap());
    assert!(off.ends_with("}\r\n"));
    assert_eq!(
        claude_overrides(&off).unwrap(),
        [("pdf".to_owned(), ClaudeSkillState::Off)]
    );

    let name_only = set_claude_override(&off, "pdf", ClaudeSkillState::NameOnly).unwrap();
    assert_eq!(
        claude_overrides(&name_only).unwrap(),
        [("pdf".to_owned(), ClaudeSkillState::NameOnly)]
    );
    let on = set_claude_override(&name_only, "pdf", ClaudeSkillState::On).unwrap();
    assert!(!on.contains("skillOverrides"));
    assert_eq!(on, CLAUDE_SETTINGS);
    // Already in the wanted state: the text is returned untouched.
    assert_eq!(
        set_claude_override(CLAUDE_SETTINGS, "pdf", ClaudeSkillState::On).unwrap(),
        CLAUDE_SETTINGS
    );
}

#[test]
fn claude_edge_cases() {
    let fresh = set_claude_override("", "a-b", ClaudeSkillState::UserInvocableOnly).unwrap();
    assert_eq!(
        fresh,
        "{\n  \"skillOverrides\": {\n    \"a-b\": \"user-invocable-only\"\n  }\n}\n"
    );
    assert!(matches!(
        set_claude_override("[1]", "a", ClaudeSkillState::Off),
        Err(Error::Settings(_))
    ));
    assert!(matches!(
        set_claude_override("{ broken", "a", ClaudeSkillState::Off),
        Err(Error::Settings(_))
    ));
    assert!(matches!(
        set_claude_override("{\"skillOverrides\": 3}", "a", ClaudeSkillState::Off),
        Err(Error::Settings(_))
    ));
    assert!(matches!(
        set_claude_override("{}", "a\u{202E}", ClaudeSkillState::Off),
        Err(Error::InvalidName { .. })
    ));
    // Other overrides stay when one is cleared.
    let two = "{\"skillOverrides\": {\"a\": \"off\", \"b\": \"name-only\", \"c\": \"weird\"}}";
    let cleared = set_claude_override(two, "a", ClaudeSkillState::On).unwrap();
    let v: Value = serde_json::from_str(&cleared).unwrap();
    assert_eq!(v["skillOverrides"]["b"], "name-only");
    assert_eq!(v["skillOverrides"]["c"], "weird");
    assert_eq!(claude_overrides(two).unwrap().len(), 2);
}

#[test]
fn claude_layers() {
    let user =
        claude_overrides("{\"skillOverrides\": {\"x\": \"off\", \"y\": \"name-only\"}}").unwrap();
    let local = claude_overrides("{\"skillOverrides\": {\"x\": \"on\"}}").unwrap();
    let layers = [user, local];
    assert_eq!(claude_effective_state(&layers, "x"), ClaudeSkillState::On);
    assert_eq!(
        claude_effective_state(&layers, "y"),
        ClaudeSkillState::NameOnly
    );
    assert_eq!(claude_effective_state(&layers, "z"), ClaudeSkillState::On);
}

const CODEX_CONFIG: &str = r#"# my settings
model = "gpt-5" # inline comment

[profiles.fast]
model = "mini"

[[skills.config]]
name = "other"
enabled = false

[mcp_servers.docs]
command = "docs-server"
"#;

#[test]
fn codex_off_and_back_on_keeps_other_keys() {
    let md = Path::new("C:/Users/u/.agents/skills/pdf/SKILL.md");
    let sel = CodexSelector::Path("C:/Users/u/.agents/skills/pdf/SKILL.md".into());
    let off = set_codex_enabled(CODEX_CONFIG, &sel, md, "pdf", false).unwrap();
    assert!(
        off.starts_with("# my settings\nmodel = \"gpt-5\" # inline comment\n"),
        "{off}"
    );
    assert!(off.contains("[profiles.fast]\nmodel = \"mini\""));
    assert!(off.contains("[mcp_servers.docs]\ncommand = \"docs-server\""));
    let rules = codex_rules(&off).unwrap();
    assert_eq!(rules.len(), 2);
    assert!(!codex_is_enabled(&rules, md, "pdf"));
    assert!(codex_is_enabled(
        &rules,
        Path::new("C:/elsewhere/pdf/SKILL.md"),
        "pdf"
    ));
    assert!(!codex_is_enabled(
        &rules,
        Path::new("x/other/SKILL.md"),
        "other"
    ));

    let on = set_codex_enabled(&off, &sel, md, "pdf", true).unwrap();
    assert_eq!(on, CODEX_CONFIG);
}

#[test]
fn codex_name_selector_and_overrides() {
    let md = Path::new("/p/.agents/skills/other/SKILL.md");
    // `other` is disabled by name; enabling one copy by path adds an entry after it.
    let sel = CodexSelector::Path("/p/.agents/skills/other/SKILL.md".into());
    let on = set_codex_enabled(CODEX_CONFIG, &sel, md, "other", true).unwrap();
    let rules = codex_rules(&on).unwrap();
    assert!(codex_is_enabled(&rules, md, "other"));
    assert!(!codex_is_enabled(
        &rules,
        Path::new("/q/other/SKILL.md"),
        "other"
    ));
    // Enabling by name removes the name entry.
    let by_name = set_codex_enabled(
        CODEX_CONFIG,
        &CodexSelector::Name("other".into()),
        md,
        "other",
        true,
    )
    .unwrap();
    assert!(codex_rules(&by_name).unwrap().is_empty());
    assert!(by_name.contains("[mcp_servers.docs]"));
}

#[test]
fn codex_empty_inline_and_malformed() {
    let md = Path::new("/s/a/SKILL.md");
    let fresh = set_codex_enabled("", &CodexSelector::Name("a".into()), md, "a", false).unwrap();
    assert_eq!(
        fresh.trim(),
        "[[skills.config]]\nname = \"a\"\nenabled = false"
    );
    let inline = "skills = { config = [ { name = \"b\", enabled = false } ] }\n";
    let edited =
        set_codex_enabled(inline, &CodexSelector::Name("a".into()), md, "a", false).unwrap();
    let rules = codex_rules(&edited).unwrap();
    assert_eq!(rules.len(), 2);
    assert!(edited.starts_with("skills = {"));
    assert!(matches!(codex_rules("skills = 3"), Err(Error::Settings(_))));
    assert!(matches!(
        codex_rules("[skills]\nconfig = 1"),
        Err(Error::Settings(_))
    ));
    assert!(matches!(codex_rules("not toml ="), Err(Error::Settings(_))));
    // Entries with both selectors or none are ignored, as Codex refuses them.
    let odd = "[[skills.config]]\nname = \"a\"\npath = \"/x\"\nenabled = false\n[[skills.config]]\nenabled = false\n";
    assert!(codex_rules(odd).unwrap().is_empty());
}

#[test]
fn atomic_write_and_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(".claude").join("settings.local.json");
    let snap = read_snapshot(&path).unwrap();
    assert!(!snap.existed);
    let text = set_claude_override(&snap.text, "pdf", ClaudeSkillState::Off).unwrap();
    write_atomic(&snap, &text).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

    let snap2 = read_snapshot(&path).unwrap();
    std::fs::write(&path, "{\"changed\": true}").unwrap();
    let again = set_claude_override(&snap2.text, "pdf", ClaudeSkillState::On).unwrap();
    assert!(matches!(
        write_atomic(&snap2, &again),
        Err(Error::Conflict(_))
    ));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{\"changed\": true}"
    );
    // No temporary files are left next to it.
    let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
}

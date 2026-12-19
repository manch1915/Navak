//! Fixed skills, notes and an instruction file for the snapshots of the skills, memory
//! and instructions screens.

use navak_core::model::AgentKind;
use navak_ipc::{
    InstructionsView, InstructionsWritten, NoteHit, NoteHits, NoteList, NoteSummary, NoteView,
    Reply, SkillCatalog, SkillCatalogEntry, SkillInfo, SkillList, SkillSource,
};

fn skill(
    agent: AgentKind,
    source: SkillSource,
    name: &str,
    description: &str,
    on: bool,
) -> SkillInfo {
    SkillInfo {
        agent,
        source,
        project_dir: None,
        plugin: None,
        dir: format!(r"C:\Users\me\.claude\skills\{name}"),
        skill_md: format!(r"C:\Users\me\.claude\skills\{name}\SKILL.md"),
        name: name.to_owned(),
        description: description.to_owned(),
        state: if on { "on" } else { "off" }.to_owned(),
        toggleable: true,
        is_link: false,
        shadowed_by: None,
        listing_chars: 0,
        body_chars: 0,
        notes: Vec::new(),
    }
}

pub(crate) fn skills() -> Reply {
    Reply::Skills(SkillList {
        skills: vec![
            skill(
                AgentKind::Claude,
                SkillSource::User,
                "pdf",
                "Reads and fills PDF forms",
                true,
            ),
            skill(
                AgentKind::Claude,
                SkillSource::User,
                "systematic-debugging",
                "Finds the cause of a bug before proposing fixes",
                true,
            ),
            skill(
                AgentKind::Claude,
                SkillSource::Project,
                "gpui-kit",
                "Builds desktop windows with GPUI Kit",
                true,
            ),
            skill(
                AgentKind::Claude,
                SkillSource::Plugin,
                "frontend-design",
                "Distinctive interfaces without templated defaults",
                false,
            ),
            skill(
                AgentKind::Codex,
                SkillSource::User,
                "rust-best-practices",
                "Idiomatic Rust: ownership, errors, tests",
                true,
            ),
        ],
        problems: Vec::new(),
    })
}

pub(crate) fn catalog() -> Reply {
    Reply::SkillCatalog(SkillCatalog {
        entries: vec![SkillCatalogEntry {
            id: "anthropics/skills/pdf".to_owned(),
            repo: "anthropics/skills".to_owned(),
            skill: "pdf".to_owned(),
            name: "pdf".to_owned(),
            installs: 4210,
        }],
    })
}

pub(crate) fn notes() -> Reply {
    let note = |path: &str, title: &str| NoteSummary {
        path: path.to_owned(),
        title: title.to_owned(),
        note_type: Some("note".to_owned()),
        tags: Vec::new(),
        modified: None,
    };
    Reply::Notes(NoteList {
        root: r"C:\Users\me\basic-memory".to_owned(),
        notes: vec![
            note("infra/Caddy on demo-web.md", "Caddy on demo-web"),
            note("navak/Why rootless Docker.md", "Why rootless Docker"),
            note("tools/ripgrep on Windows.md", "ripgrep on Windows"),
            note("clients/Price rules.md", "Price rules"),
        ],
        total: 4,
        skipped: 0,
        limited: false,
    })
}

pub(crate) fn hits(query: &str) -> Reply {
    Reply::NoteHits(NoteHits {
        hits: vec![NoteHit {
            path: "infra/Caddy on demo-web.md".to_owned(),
            title: "Caddy on demo-web".to_owned(),
            snippet: format!("… one Caddyfile for every site; {query} …"),
        }],
        limited: false,
    })
}

pub(crate) fn note(path: &str) -> Reply {
    Reply::Note(Box::new(NoteView {
        path: path.to_owned(),
        title: "Caddy on demo-web".to_owned(),
        note_type: Some("note".to_owned()),
        tags: vec!["infra".to_owned()],
        text: "# Caddy on demo-web\n\nOne shared `Caddyfile` for every site.\n\n- [fact] reload with `caddy reload`\n- [gotcha] keep the admin port closed\n".to_owned(),
        fingerprint: "a".repeat(64),
        observations: Vec::new(),
        relations: Vec::new(),
        modified: None,
    }))
}

pub(crate) fn instructions(path: &str) -> Reply {
    Reply::Instructions(Box::new(InstructionsView {
        path: path.to_owned(),
        exists: true,
        text: "# Project rules\n\nRead `docs/STATUS.md` first.\n\n## Code\n\n- Rust stable, edition 2024\n- No `unwrap()` outside tests\n- **Every** feature comes with a test\n".to_owned(),
        fingerprint: "b".repeat(64),
    }))
}

pub(crate) fn written(path: &str) -> Reply {
    Reply::InstructionsWritten(InstructionsWritten {
        path: path.to_owned(),
        fingerprint: "c".repeat(64),
        backup: Some(format!("{path}.bak")),
    })
}

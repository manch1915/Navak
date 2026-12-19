//! Listing skills of both agents from caller-given roots in temporary folders.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use navak_skills::inventory::{
    Agent, ClaudeRoots, CodexRoots, InventoryRequest, SettingsLayer, SkillScope, SkillState,
    list_skills, project_dirs,
};
use navak_skills::state::ClaudeSkillState;

fn skill(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} does things\n---\nbody\n"),
    )
    .unwrap();
    dir
}

struct Layout {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    cwd: PathBuf,
    plugin: PathBuf,
}

fn layout() -> Layout {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("with space и юникод");
    let home = base.join("home");
    let repo = base.join("outer").join("repo");
    let cwd = repo.join("sub").join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let claude_user = home.join(".claude").join("skills");
    skill(&claude_user, "alpha");
    skill(&claude_user, "dup");
    skill(&claude_user.join("synced"), "syn");
    skill(
        &claude_user.join(".navak-staging").join("install-x"),
        "half",
    );
    std::fs::create_dir_all(claude_user.join("no-skill-md")).unwrap();
    skill(&home.join(".agents").join("skills"), "beta");
    skill(&repo.join(".claude").join("skills"), "dup");
    skill(&repo.join("sub").join(".claude").join("skills"), "near");
    skill(&repo.join(".agents").join("skills"), "gamma");
    // Above the repository root: never read.
    skill(
        &base.join("outer").join(".claude").join("skills"),
        "outside",
    );
    skill(
        &base.join("outer").join(".agents").join("skills"),
        "outside-codex",
    );
    let plugin = base.join("plugins").join("myplug");
    skill(&plugin.join("skills"), "plug-skill");
    // A malformed skill is still listed.
    let broken = repo.join(".claude").join("skills").join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(
        broken.join("SKILL.md"),
        b"---\nname: [oops\n---\n\xff\xfe body",
    )
    .unwrap();
    Layout {
        _tmp: tmp,
        home,
        repo,
        cwd,
        plugin,
    }
}

#[test]
fn lists_both_agents_with_sources_and_states() {
    let l = layout();
    let gamma_md = l
        .repo
        .join(".agents")
        .join("skills")
        .join("gamma")
        .join("SKILL.md");
    let codex_config = format!(
        "[[skills.config]]\npath = '{}'\nenabled = false\n",
        gamma_md.display()
    );
    let req = InventoryRequest {
        cwd: l.cwd.clone(),
        repo_root: Some(l.repo.clone()),
        claude: Some(ClaudeRoots {
            managed_skills: None,
            user_skills: Some(l.home.join(".claude").join("skills")),
            plugin_dirs: vec![l.plugin.clone()],
            settings: vec![
                SettingsLayer {
                    path: None,
                    text: "{\"skillOverrides\": {\"alpha\": \"off\", \"plug-skill\": \"off\"}}"
                        .into(),
                },
                SettingsLayer {
                    path: None,
                    text: "{\"skillOverrides\": {\"near\": \"name-only\"}}".into(),
                },
            ],
        }),
        codex: Some(CodexRoots {
            admin_skills: None,
            user_skills: Some(l.home.join(".agents").join("skills")),
            config: Some(codex_config),
        }),
    };
    let inv = list_skills(&req);
    assert!(inv.problems.is_empty(), "{:?}", inv.problems);
    let names: Vec<(Agent, &str)> = inv
        .entries
        .iter()
        .map(|e| (e.agent, e.name.as_str()))
        .collect();
    for absent in ["outside", "outside-codex", "half", "no-skill-md"] {
        assert!(
            !names.iter().any(|(_, n)| *n == absent),
            "{absent} listed: {names:?}"
        );
    }

    let claude_state = |name: &str| {
        inv.copies(Agent::ClaudeCode, name)
            .next()
            .map(|e| e.state)
            .unwrap()
    };
    assert_eq!(
        claude_state("alpha"),
        SkillState::ClaudeCode {
            state: ClaudeSkillState::Off
        }
    );
    assert_eq!(
        claude_state("near"),
        SkillState::ClaudeCode {
            state: ClaudeSkillState::NameOnly
        }
    );
    let syn = inv.copies(Agent::ClaudeCode, "syn").next().unwrap();
    assert_eq!(syn.scope, SkillScope::Synced);

    // Two copies of `dup`: the personal one wins, the project one is hidden by it.
    let dups: Vec<_> = inv.copies(Agent::ClaudeCode, "dup").collect();
    assert_eq!(dups.len(), 2);
    assert_eq!(dups[0].scope, SkillScope::User);
    assert!(dups[0].shadowed_by.is_none());
    assert_eq!(dups[1].scope, SkillScope::Project { dir: l.repo });
    assert_eq!(dups[1].shadowed_by.as_deref(), Some(dups[0].dir.as_path()));

    // Plugin skills: listed, not switchable, overrides do not apply.
    let plug = inv.copies(Agent::ClaudeCode, "plug-skill").next().unwrap();
    assert!(!plug.toggleable);
    assert_eq!(
        plug.scope,
        SkillScope::Plugin {
            plugin: "myplug".into()
        }
    );
    assert_eq!(
        plug.state,
        SkillState::ClaudeCode {
            state: ClaudeSkillState::On
        }
    );

    let broken = inv.copies(Agent::ClaudeCode, "broken").next().unwrap();
    assert!(!broken.notes.is_empty());

    let gamma = inv.copies(Agent::Codex, "gamma").next().unwrap();
    assert_eq!(gamma.state, SkillState::Codex { enabled: false });
    let beta = inv.copies(Agent::Codex, "beta").next().unwrap();
    assert_eq!(beta.state, SkillState::Codex { enabled: true });
    assert_eq!(beta.scope, SkillScope::User);
    assert!(beta.listing_chars > 0);
}

#[test]
fn without_repository_root_only_the_working_folder() {
    let l = layout();
    let req = InventoryRequest {
        cwd: l.repo.clone(),
        repo_root: None,
        claude: Some(ClaudeRoots::default()),
        codex: Some(CodexRoots::default()),
    };
    let inv = list_skills(&req);
    let mut names: Vec<&str> = inv.entries.iter().map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["broken", "dup", "gamma"]);

    // A repository root that is not above the working folder is ignored.
    assert_eq!(
        project_dirs(&l.cwd, Some(Path::new("/elsewhere"))),
        vec![l.cwd.clone()]
    );
    assert_eq!(project_dirs(&l.cwd, Some(&l.repo)).len(), 3);
}

#[test]
fn nothing_requested_reads_nothing() {
    let l = layout();
    let req = InventoryRequest {
        cwd: l.cwd.clone(),
        repo_root: Some(l.repo),
        claude: None,
        codex: None,
    };
    assert!(list_skills(&req).entries.is_empty());
}

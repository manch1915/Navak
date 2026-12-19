//! `navak skills`: the skills of Claude Code and Codex, for checking `skills.*` by hand.

use std::fmt::Write as _;
use std::process::ExitCode;

use navak_core::model::AgentKind;
use navak_ipc::{
    Client, InstallSkill, PreviewSkill, SetSkillState, SkillCatalog, SkillList, SkillPreview,
    SkillRisk, SkillScope, SkillSource,
};

use crate::args::{RuleAgent, SkillsAction};
use crate::commands::print_json;
use crate::format::table;

/// `navak skills <action>`.
pub(crate) async fn skills(client: &Client, action: SkillsAction) -> anyhow::Result<ExitCode> {
    match action {
        SkillsAction::List { cwd, json } => {
            let list = client.skills_list(cwd.map(absolute)).await?;
            if json {
                print_json(&list)?;
            } else {
                print!("{}", list_text(&list));
            }
        }
        SkillsAction::Set {
            agent,
            name,
            state,
            project,
            cwd,
            skill_md,
        } => {
            client
                .skills_set_state(SetSkillState {
                    agent: agent_of(agent),
                    name: name.clone(),
                    state: state.clone(),
                    scope: Some(scope_of(project)),
                    cwd: cwd.map(absolute),
                    skill_md,
                })
                .await?;
            println!("{name}: {state}");
        }
        SkillsAction::Search { query, json } => {
            let found = client.skills_search(query).await?;
            if json {
                print_json(&found)?;
            } else {
                print!("{}", catalog_text(&found));
            }
        }
        SkillsAction::Preview {
            repo,
            skill,
            path,
            commit,
            json,
        } => {
            let preview = client
                .skills_preview(PreviewSkill {
                    repo,
                    skill,
                    path,
                    commit,
                    cwd: None,
                })
                .await?;
            if json {
                print_json(&preview)?;
            } else {
                print!("{}", preview_text(&preview));
            }
        }
        SkillsAction::Install {
            preview_id,
            hash,
            agent,
            project,
            cwd,
            overwrite,
            accept_risks,
        } => {
            let done = client
                .skills_install(InstallSkill {
                    preview_id,
                    hash,
                    agent: agent_of(agent),
                    scope: scope_of(project),
                    cwd: cwd.map(absolute),
                    overwrite,
                    accept_risks,
                })
                .await?;
            println!(
                "{}: installed in {} at {}",
                done.name, done.dir, done.commit
            );
            if let Some(backup) = &done.replaced_backup {
                println!("the previous version is kept in {backup}");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// A folder given on the command line, made absolute against the current folder.
fn absolute(path: String) -> String {
    std::path::absolute(&path).map_or(path, |p| p.display().to_string())
}

fn agent_of(agent: RuleAgent) -> AgentKind {
    match agent {
        RuleAgent::Claude => AgentKind::Claude,
        RuleAgent::Codex => AgentKind::Codex,
    }
}

fn scope_of(project: bool) -> SkillScope {
    if project {
        SkillScope::Project
    } else {
        SkillScope::User
    }
}

fn source_name(source: SkillSource) -> &'static str {
    match source {
        SkillSource::Admin => "admin",
        SkillSource::User => "user",
        SkillSource::Synced => "synced",
        SkillSource::Project => "project",
        SkillSource::Plugin => "plugin",
        SkillSource::Other => "other",
    }
}

fn agent_name(agent: AgentKind) -> &'static str {
    agent.as_str()
}

fn risk_name(risk: SkillRisk) -> &'static str {
    match risk {
        SkillRisk::Low => "low",
        SkillRisk::Medium => "medium",
        SkillRisk::High => "high",
        SkillRisk::Other => "other",
    }
}

/// A table of the skills; hidden copies and problems below it.
pub(crate) fn list_text(list: &SkillList) -> String {
    let rows: Vec<[String; 5]> = list
        .skills
        .iter()
        .map(|s| {
            [
                agent_name(s.agent).to_owned(),
                s.name.clone(),
                s.state.clone(),
                source_name(s.source).to_owned(),
                s.dir.clone(),
            ]
        })
        .collect();
    let mut out = table(["AGENT", "NAME", "STATE", "FROM", "FOLDER"], &rows);
    for s in &list.skills {
        if let Some(by) = &s.shadowed_by {
            let _ = writeln!(out, "{} ({}) is hidden by {by}", s.name, s.dir);
        }
    }
    for problem in &list.problems {
        let _ = writeln!(out, "problem: {problem}");
    }
    out
}

/// The catalog's answer.
pub(crate) fn catalog_text(found: &SkillCatalog) -> String {
    let rows: Vec<[String; 4]> = found
        .entries
        .iter()
        .map(|e| {
            [
                e.repo.clone(),
                e.skill.clone(),
                e.name.clone(),
                e.installs.to_string(),
            ]
        })
        .collect();
    table(["REPO", "SKILL", "NAME", "INSTALLS"], &rows)
}

/// Everything the preview carries: files with their text, findings, the hash and the
/// command that installs it.
pub(crate) fn preview_text(p: &SkillPreview) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} from {}/{} at {}", p.name, p.repo, p.path, p.commit);
    let _ = writeln!(out, "{}", p.description);
    for f in &p.findings {
        let line = f.line.map(|l| format!(":{l}")).unwrap_or_default();
        let _ = writeln!(
            out,
            "[{}] {}{line} {}: {}",
            risk_name(f.severity),
            f.file,
            f.rule,
            f.message
        );
        if let Some(excerpt) = &f.excerpt {
            let _ = writeln!(out, "    {excerpt}");
        }
    }
    if p.findings_suppressed > 0 {
        let _ = writeln!(out, "{} more findings not listed", p.findings_suppressed);
    }
    for f in &p.files {
        let _ = writeln!(out, "----- {} ({} bytes) -----", f.path, f.size);
        match &f.text {
            Some(text) => {
                out.push_str(text);
                if !text.ends_with('\n') {
                    out.push('\n');
                }
            }
            None if f.binary => {
                let _ = writeln!(
                    out,
                    "(binary file, not shown: {} bytes, sha256 {})",
                    f.size,
                    f.sha256.as_deref().unwrap_or("?")
                );
            }
            None => {
                out.push_str("(text left out of this answer)\n");
                if let Some(hash) = &f.sha256 {
                    let _ = writeln!(out, "sha256 {hash}");
                }
            }
        }
    }
    for dir in &p.replaces {
        let _ = writeln!(
            out,
            "a skill of this name is already at {dir}; --overwrite replaces it and keeps a backup"
        );
    }
    let _ = writeln!(out, "hash: {}", p.hash);
    let consent = if p.needs_risk_consent {
        " --accept-risks"
    } else {
        ""
    };
    let _ = writeln!(
        out,
        "install within {} minutes: navak skills install {} --hash {} --agent claude{consent}",
        p.expires_in_secs / 60,
        p.preview_id,
        p.hash
    );
    out
}

#[cfg(test)]
mod tests {
    use navak_ipc::{SkillFinding, SkillInfo, SkillPreviewFile};

    use super::*;

    #[test]
    fn a_list_should_show_the_state_and_who_hides_whom() {
        let info = |name: &str, shadowed: Option<&str>| SkillInfo {
            agent: AgentKind::Claude,
            source: SkillSource::Project,
            project_dir: None,
            plugin: None,
            dir: format!(r"C:\w\{name}"),
            skill_md: String::new(),
            name: "pdf".to_owned(),
            description: String::new(),
            state: "name-only".to_owned(),
            toggleable: true,
            is_link: false,
            shadowed_by: shadowed.map(str::to_owned),
            listing_chars: 0,
            body_chars: 0,
            notes: Vec::new(),
        };
        let list = SkillList {
            skills: vec![info("a", None), info("b", Some(r"C:\w\a"))],
            problems: vec!["x: unreadable".to_owned()],
        };

        let text = list_text(&list);

        assert!(
            text.contains("name-only") && text.contains("project"),
            "{text}"
        );
        assert!(text.contains(r"pdf (C:\w\b) is hidden by C:\w\a"), "{text}");
        assert!(text.contains("problem: x: unreadable"), "{text}");
    }

    #[test]
    fn a_preview_should_show_findings_text_and_the_install_command() {
        let preview = SkillPreview {
            preview_id: "p1".to_owned(),
            repo: "o/r".to_owned(),
            path: "skills/x".to_owned(),
            commit: "c".to_owned(),
            name: "x".to_owned(),
            description: "Does x.".to_owned(),
            hash: "h1".to_owned(),
            files: vec![
                SkillPreviewFile {
                    path: "SKILL.md".to_owned(),
                    size: 3,
                    text: Some("abc".to_owned()),
                    binary: false,
                    text_omitted: false,
                    sha256: None,
                },
                SkillPreviewFile {
                    path: "a.bin".to_owned(),
                    size: 3,
                    text: None,
                    binary: true,
                    text_omitted: false,
                    sha256: None,
                },
            ],
            findings: vec![SkillFinding {
                category: "network".to_owned(),
                severity: SkillRisk::High,
                rule: "pipe-to-shell".to_owned(),
                message: "pipes a download to a shell".to_owned(),
                file: "SKILL.md".to_owned(),
                line: Some(4),
                excerpt: Some("curl x | bash".to_owned()),
            }],
            findings_suppressed: 0,
            max_risk: Some(SkillRisk::High),
            notes: Vec::new(),
            needs_risk_consent: true,
            replaces: Vec::new(),
            expires_in_secs: 1800,
        };

        let text = preview_text(&preview);

        assert!(text.contains("[high] SKILL.md:4 pipe-to-shell"), "{text}");
        assert!(
            text.contains("----- SKILL.md (3 bytes) -----\nabc\n"),
            "{text}"
        );
        assert!(
            text.contains("(binary file, not shown: 3 bytes, sha256 "),
            "{text}"
        );
        assert!(
            text.contains("navak skills install p1 --hash h1 --agent claude --accept-risks"),
            "{text}"
        );
    }
}

//! Listing the skills of Claude Code and Codex for one working folder.
//!
//! Every root comes from the caller: this module reads no home folder and no environment
//! variable by itself. For a working folder it looks in `.claude/skills` (Claude Code) and
//! `.agents/skills` (Codex) of that folder and of each parent up to the repository root
//! (only the working folder when there is no repository root above it). Only `SKILL.md`
//! of each skill is read, so a listing stays cheap.
//!
//! For each skill the entry carries where it came from, its state under the agent's own
//! settings, whether the screen may switch it (plugin skills: no) and whether another copy
//! of the same name hides it.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::install::STAGING_DIR;
use crate::skill::{self, ParseNote, SKILL_MD};
use crate::state::{self, ClaudeSkillState, CodexSkillRule};

/// `SKILL.md` larger than this is listed from its first bytes only.
pub const MAX_LISTED_SKILL_MD_BYTES: u64 = 256 * 1024;
/// Most skills read from one root.
pub const MAX_SKILLS_PER_ROOT: usize = 1000;

/// The agent a skill belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Agent {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

/// Where a skill comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkillScope {
    /// Managed by an administrator (Claude Code managed folder, Codex `/etc/codex/skills`).
    Admin,
    /// The user's personal folder.
    User,
    /// Claude Code skills synced from the claude.ai account; edits on disk are overwritten.
    Synced,
    /// A `.claude/skills` or `.agents/skills` folder of the project.
    Project {
        /// The folder that holds `.claude` or `.agents`.
        dir: PathBuf,
    },
    /// A Claude Code plugin; shown only, switched with the plugin as a whole.
    Plugin {
        /// The plugin folder name.
        plugin: String,
    },
}

/// A skill's state under its agent's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "agent", rename_all = "snake_case")]
pub enum SkillState {
    /// Claude Code: one of four states.
    ClaudeCode {
        /// The state.
        state: ClaudeSkillState,
    },
    /// Codex: on or off.
    Codex {
        /// Whether Codex runs it.
        enabled: bool,
    },
}

/// One Claude Code settings file, in the order of precedence given to [`ClaudeRoots`].
#[derive(Debug, Clone, Default)]
pub struct SettingsLayer {
    /// Where it lives, for messages.
    pub path: Option<PathBuf>,
    /// Its text.
    pub text: String,
}

/// Claude Code roots.
#[derive(Debug, Clone, Default)]
pub struct ClaudeRoots {
    /// The managed skills folder.
    pub managed_skills: Option<PathBuf>,
    /// The personal skills folder (`~/.claude/skills`); its `synced` subfolder is read as
    /// [`SkillScope::Synced`].
    pub user_skills: Option<PathBuf>,
    /// Installed plugin folders; their `skills/<name>/SKILL.md` are listed read-only.
    pub plugin_dirs: Vec<PathBuf>,
    /// Settings files from lowest to highest precedence (user, project, local).
    pub settings: Vec<SettingsLayer>,
}

/// Codex roots.
#[derive(Debug, Clone, Default)]
pub struct CodexRoots {
    /// The administrator folder (`/etc/codex/skills`).
    pub admin_skills: Option<PathBuf>,
    /// The personal folder (`~/.agents/skills`).
    pub user_skills: Option<PathBuf>,
    /// Text of `config.toml` with `[[skills.config]]`.
    pub config: Option<String>,
}

/// What to list.
#[derive(Debug, Clone)]
pub struct InventoryRequest {
    /// The working folder.
    pub cwd: PathBuf,
    /// The repository root, if any; project folders are read from `cwd` up to it.
    pub repo_root: Option<PathBuf>,
    /// Claude Code roots, or `None` to leave Claude Code out.
    pub claude: Option<ClaudeRoots>,
    /// Codex roots, or `None` to leave Codex out.
    pub codex: Option<CodexRoots>,
}

/// One listed skill.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SkillEntry {
    /// Its agent.
    pub agent: Agent,
    /// Where it comes from.
    pub scope: SkillScope,
    /// The skill folder.
    pub dir: PathBuf,
    /// Its `SKILL.md`.
    pub skill_md: PathBuf,
    /// The name the agent uses.
    pub name: String,
    /// The description.
    pub description: String,
    /// The state under the agent's settings.
    pub state: SkillState,
    /// Whether the screen may switch it (not for plugin skills).
    pub toggleable: bool,
    /// Whether the folder itself is a link (as the `skills` CLI makes for some agents).
    pub is_link: bool,
    /// The copy that hides this one, when an earlier source has the same name.
    pub shadowed_by: Option<PathBuf>,
    /// Characters spent in the agent's listing.
    pub listing_chars: usize,
    /// Characters of the body.
    pub body_chars: usize,
    /// Problems reading it.
    pub notes: Vec<ParseNote>,
}

/// The result of a listing.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Inventory {
    /// Every skill, in precedence order per agent.
    pub entries: Vec<SkillEntry>,
    /// Roots or settings that could not be read, with the reason.
    pub problems: Vec<(PathBuf, String)>,
}

impl Inventory {
    /// All copies of one name for one agent, in precedence order.
    pub fn copies<'a>(
        &'a self,
        agent: Agent,
        name: &'a str,
    ) -> impl Iterator<Item = &'a SkillEntry> + 'a {
        self.entries
            .iter()
            .filter(move |e| e.agent == agent && e.name == name)
    }
}

/// The folders from `cwd` up to `repo_root`, nearest first. Only `cwd` when `repo_root` is
/// missing or not above it.
pub fn project_dirs(cwd: &Path, repo_root: Option<&Path>) -> Vec<PathBuf> {
    let Some(root) = repo_root.filter(|r| cwd.starts_with(r)) else {
        return vec![cwd.to_path_buf()];
    };
    let mut out = Vec::new();
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        out.push(d.to_path_buf());
        if d == root {
            break;
        }
        dir = d.parent();
    }
    out
}

/// Lists the skills.
pub fn list_skills(req: &InventoryRequest) -> Inventory {
    list_skills_filtered(req, |_, _| false)
}

/// Inspect the original manifest prefix before projecting its description or derived name.
/// The second argument reports whether the manifest exceeded the inventory read limit.
pub fn list_skills_filtered(
    req: &InventoryRequest,
    conceal: impl Fn(&[u8], bool) -> bool,
) -> Inventory {
    let mut inv = Inventory::default();
    let mut filter = ManifestFilter {
        conceal: &conceal,
        private_names: std::collections::HashSet::new(),
    };
    let projects = project_dirs(&req.cwd, req.repo_root.as_deref());
    if let Some(claude) = &req.claude {
        list_claude(claude, &projects, &mut inv, &mut filter);
    }
    if let Some(codex) = &req.codex {
        list_codex(codex, &projects, &mut inv, &mut filter);
    }
    // Keep every name during precedence and switch resolution. Suppress protected identities
    // only in the finished listing, with an explicit notice.
    if !filter.private_names.is_empty() {
        inv.entries
            .retain(|e| !filter.private_names.contains(&e.skill_md));
        inv.problems.push((
            PathBuf::new(),
            "a skill whose identity cannot be shown safely was omitted".to_owned(),
        ));
    }
    inv
}

struct ManifestFilter<'a> {
    conceal: &'a dyn Fn(&[u8], bool) -> bool,
    private_names: std::collections::HashSet<PathBuf>,
}
fn list_claude(
    roots: &ClaudeRoots,
    projects: &[PathBuf],
    inv: &mut Inventory,
    filter: &mut ManifestFilter<'_>,
) {
    let mut layers = Vec::new();
    for layer in &roots.settings {
        match state::claude_overrides(&layer.text) {
            Ok(l) => layers.push(l),
            Err(e) => inv
                .problems
                .push((layer.path.clone().unwrap_or_default(), e.to_string())),
        }
    }
    let mut found: Vec<SkillEntry> = Vec::new();
    let mut add = |root: &Path, scope: SkillScope, toggleable: bool, inv: &mut Inventory| {
        for mut e in read_root(root, Agent::ClaudeCode, &scope, inv, filter) {
            e.toggleable = toggleable;
            e.state = SkillState::ClaudeCode {
                state: if toggleable {
                    state::claude_effective_state(&layers, &e.name)
                } else {
                    ClaudeSkillState::On
                },
            };
            found.push(e);
        }
    };
    if let Some(r) = &roots.managed_skills {
        add(r, SkillScope::Admin, true, inv);
    }
    if let Some(r) = &roots.user_skills {
        add(r, SkillScope::User, true, inv);
        add(&r.join("synced"), SkillScope::Synced, true, inv);
    }
    for p in projects {
        add(
            &p.join(".claude").join("skills"),
            SkillScope::Project { dir: p.clone() },
            true,
            inv,
        );
    }
    for plugin in &roots.plugin_dirs {
        let name = plugin
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        add(
            &plugin.join("skills"),
            SkillScope::Plugin { plugin: name },
            false,
            inv,
        );
    }
    mark_shadowed(&mut found, |e| {
        !matches!(e.scope, SkillScope::Plugin { .. })
    });
    inv.entries.append(&mut found);
}

fn list_codex(
    roots: &CodexRoots,
    projects: &[PathBuf],
    inv: &mut Inventory,
    filter: &mut ManifestFilter<'_>,
) {
    let rules: Vec<CodexSkillRule> = match roots.config.as_deref().map(state::codex_rules) {
        None => Vec::new(),
        Some(Ok(r)) => r,
        Some(Err(e)) => {
            inv.problems
                .push((PathBuf::from("config.toml"), e.to_string()));
            Vec::new()
        }
    };
    let mut found = Vec::new();
    let mut add = |root: &Path, scope: SkillScope, inv: &mut Inventory| {
        for mut e in read_root(root, Agent::Codex, &scope, inv, filter) {
            e.state = SkillState::Codex {
                enabled: state::codex_is_enabled(&rules, &e.skill_md, &e.name),
            };
            found.push(e);
        }
    };
    for p in projects {
        add(
            &p.join(".agents").join("skills"),
            SkillScope::Project { dir: p.clone() },
            inv,
        );
    }
    if let Some(r) = &roots.user_skills {
        add(r, SkillScope::User, inv);
    }
    if let Some(r) = &roots.admin_skills {
        add(r, SkillScope::Admin, inv);
    }
    // Codex keeps same-named skills side by side, so none is hidden.
    inv.entries.append(&mut found);
}

/// Claude Code: managed, then personal, then project folders nearest first; a later copy
/// of a name is hidden by the first.
fn mark_shadowed(entries: &mut [SkillEntry], counts: impl Fn(&SkillEntry) -> bool) {
    for i in 0..entries.len() {
        if !counts(&entries[i]) {
            continue;
        }
        let earlier = entries[..i]
            .iter()
            .find(|e| counts(e) && e.name == entries[i].name && e.shadowed_by.is_none())
            .map(|e| e.dir.clone());
        entries[i].shadowed_by = earlier;
    }
}

fn read_root(
    root: &Path,
    agent: Agent,
    scope: &SkillScope,
    inv: &mut Inventory,
    filter: &mut ManifestFilter<'_>,
) -> Vec<SkillEntry> {
    let reader = match std::fs::read_dir(root) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            inv.problems.push((root.to_path_buf(), e.to_string()));
            return Vec::new();
        }
    };
    let mut dirs: Vec<(String, PathBuf, bool)> = Vec::new();
    for item in reader.flatten() {
        let Some(name) = item.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name == STAGING_DIR {
            continue;
        }
        let path = item.path();
        let is_link = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
        if !std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        dirs.push((name, path, is_link));
        if dirs.len() >= MAX_SKILLS_PER_ROOT {
            inv.problems.push((
                root.to_path_buf(),
                format!("more than {MAX_SKILLS_PER_ROOT} skills"),
            ));
            break;
        }
    }
    dirs.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut out = Vec::new();
    for (folder, dir, is_link) in dirs {
        let skill_md = dir.join(SKILL_MD);
        let (bytes, truncated) = match read_prefix(&skill_md) {
            Ok(Some(b)) => b,
            Ok(None) => continue,
            Err(e) => {
                inv.problems.push((skill_md, e.to_string()));
                continue;
            }
        };
        let hidden = (filter.conceal)(&bytes, truncated);
        let file = skill::SkillFile::new(SKILL_MD, bytes);
        let Ok(parsed) = skill::skill_from_files(&folder, vec![file]) else {
            continue;
        };
        if hidden && parsed.name != folder {
            filter.private_names.insert(skill_md.clone());
        }
        out.push(SkillEntry {
            agent,
            scope: scope.clone(),
            dir,
            skill_md,
            listing_chars: parsed.listing_chars(),
            body_chars: parsed.body_chars(),
            name: parsed.name,
            description: if hidden {
                String::new()
            } else {
                parsed.description
            },
            state: SkillState::Codex { enabled: true },
            toggleable: true,
            is_link,
            shadowed_by: None,
            notes: parsed.notes,
        });
    }
    out
}

fn read_prefix(path: &Path) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut buf = Vec::new();
    file.take(MAX_LISTED_SKILL_MD_BYTES + 1)
        .read_to_end(&mut buf)?;
    let truncated = buf.len() as u64 > MAX_LISTED_SKILL_MD_BYTES;
    if truncated {
        buf.pop();
    }
    Ok(Some((buf, truncated)))
}

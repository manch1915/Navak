//! Which instruction files Claude Code loads.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::walk::{WalkLimits, excluded, markdown_files, subfolders};
use super::{
    AgentsMdMode, FileState, Load, Origin, Request, RulesFile, chain, drive_root, file_size,
    same_file_key,
};

/// Rule files looked at in one `rules` folder.
const MAX_RULE_FILES: usize = 1_000;

const CLAUDE_FILES: &[&str] = &["CLAUDE.md", ".claude/CLAUDE.md"];
const LOCAL_FILE: &str = "CLAUDE.local.md";
const AGENTS_FILES: &[&str] = &["AGENTS.md", ".claude/AGENTS.md"];

struct Builder<'a> {
    request: &'a Request,
    seen: HashSet<PathBuf>,
    list: Vec<RulesFile>,
}

impl Builder<'_> {
    /// Adds an existing file; returns false (and adds nothing) if it does not exist.
    fn add(&mut self, path: PathBuf, origin: Origin, load: Load, shadowed: bool) -> bool {
        let Some(size) = file_size(&path) else {
            return false;
        };
        let key = same_file_key(&path);
        let state = if !self.seen.insert(key) {
            FileState::Duplicate
        } else if origin != Origin::Managed && excluded(&path, &self.request.claude.excludes) {
            FileState::Excluded
        } else if shadowed {
            FileState::ShadowedByClaudeMd
        } else if size > self.request.limits.max_file_bytes {
            FileState::TooLarge
        } else {
            FileState::Read
        };
        self.list.push(RulesFile {
            path,
            origin,
            load,
            state,
            size: Some(size),
        });
        true
    }

    fn absent(&mut self, path: PathBuf, origin: Origin) {
        self.list.push(RulesFile {
            path,
            origin,
            load: Load::Startup,
            state: FileState::Absent,
            size: None,
        });
    }

    /// Adds the `*.md` files of a `rules` folder; a rule with `paths` loads when a matching
    /// file is touched, the others with `load`.
    fn add_rules(&mut self, dir: &Path, origin: Origin, load: &Load) {
        let limits = WalkLimits {
            max_files: MAX_RULE_FILES,
            max_depth: self.request.limits.max_rule_depth,
            max_dirs: self.request.limits.max_rule_dirs,
        };
        for path in markdown_files(dir, &limits) {
            let rule_load = match rule_paths(&path, self.request.limits.max_file_bytes) {
                Some(paths) => Load::WhenPathsMatch(paths),
                None => load.clone(),
            };
            self.add(path, origin, rule_load, false);
        }
    }
}

/// The `paths` field of a rule file's front matter, if it has a non-empty one.
pub(super) fn rule_paths(path: &Path, limit: u64) -> Option<Vec<String>> {
    let bytes = crate::text::read_bytes(path, limit).ok()?;
    let (text, _, _) = crate::text::decode(&bytes).ok()?;
    let found = crate::frontmatter::locate(&text)?;
    let paths = found.front.get("paths")?.as_list();
    (!paths.is_empty()).then_some(paths)
}

fn has_claude_file(dir: &Path, user_file: Option<&Path>) -> bool {
    CLAUDE_FILES
        .iter()
        .chain(std::iter::once(&LOCAL_FILE))
        .map(|name| dir.join(name))
        .filter(|p| user_file.is_none_or(|u| same_file_key(p) != u))
        .any(|p| file_size(&p).is_some())
}

pub(super) fn resolve(request: &Request) -> Vec<RulesFile> {
    let mut b = Builder {
        request,
        seen: HashSet::new(),
        list: Vec::new(),
    };
    let mode = request.claude.agents_md;

    if let Some(managed) = &request.managed_file {
        b.add(managed.clone(), Origin::Managed, Load::Startup, false);
    }

    let user_file = request
        .agent_home
        .as_ref()
        .map(|home| home.join("CLAUDE.md"));
    if let Some(home) = &request.agent_home {
        let file = home.join("CLAUDE.md");
        if !b.add(file.clone(), Origin::User, Load::Startup, false) {
            b.absent(file, Origin::User);
        }
        b.add_rules(&home.join("rules"), Origin::UserRule, &Load::Startup);
    }
    let user_key = user_file.as_deref().map(same_file_key);

    let top = request
        .top
        .clone()
        .unwrap_or_else(|| drive_root(&request.cwd).to_owned());
    let dirs = chain(&top, &request.cwd);
    let any_claude = dirs.iter().any(|d| has_claude_file(d, user_key.as_deref()));
    let shadow_agents = mode == AgentsMdMode::ClaudeMdOrAgentsMd && any_claude;

    for dir in &dirs {
        let is_cwd = *dir == request.cwd;
        for name in CLAUDE_FILES {
            let path = dir.join(name);
            if !b.add(path.clone(), Origin::Project, Load::Startup, false)
                && is_cwd
                && *name == "CLAUDE.md"
            {
                b.absent(path, Origin::Project);
            }
        }
        if mode == AgentsMdMode::ClaudeMdAndAgentsMd {
            for name in AGENTS_FILES {
                b.add(dir.join(name), Origin::Project, Load::Startup, false);
            }
        }
        b.add(dir.join(LOCAL_FILE), Origin::Local, Load::Startup, false);
        if mode == AgentsMdMode::ClaudeMdOrAgentsMd {
            for name in AGENTS_FILES {
                b.add(
                    dir.join(name),
                    Origin::Project,
                    Load::Startup,
                    shadow_agents,
                );
            }
        }
    }

    let rule_dirs: Vec<&PathBuf> = match &request.project_root {
        Some(root) => dirs.iter().filter(|d| d.starts_with(root)).collect(),
        None => vec![&request.cwd],
    };
    for dir in rule_dirs {
        b.add_rules(
            &dir.join(".claude").join("rules"),
            Origin::ProjectRule,
            &Load::Startup,
        );
    }

    if let Some(memory) = &request.auto_memory
        && !b.add(memory.clone(), Origin::AutoMemory, Load::Startup, false)
    {
        b.absent(memory.clone(), Origin::AutoMemory);
    }

    let limits = &request.limits;
    for sub in subfolders(&request.cwd, limits.max_scan_dirs, limits.max_scan_depth) {
        let load = Load::WhenFolderTouched;
        for name in CLAUDE_FILES {
            b.add(sub.join(name), Origin::Project, load.clone(), false);
        }
        b.add(sub.join(LOCAL_FILE), Origin::Local, load.clone(), false);
        let shadowed =
            mode == AgentsMdMode::ClaudeMdOrAgentsMd && (any_claude || has_claude_file(&sub, None));
        for name in AGENTS_FILES {
            b.add(sub.join(name), Origin::Project, load.clone(), shadowed);
        }
        b.add_rules(
            &sub.join(".claude").join("rules"),
            Origin::ProjectRule,
            &load,
        );
    }

    b.list
}

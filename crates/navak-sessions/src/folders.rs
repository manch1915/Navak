//! Which project a folder belongs to, and whether it is noise.
//!
//! The agents' history names a session by its working directory, so a
//! history of a few real projects arrives as hundreds of folders: git
//! worktrees of those projects, test runs in temporary folders, scratch
//! workspaces of agents, folders deleted since. This module folds a worktree
//! into the project of its repository and marks the rest as hidden, with a
//! cache per folder so a list of hundreds of folders costs a few map lookups.
//!
//! Nothing here spawns `git`: a worktree is recognised by its path
//! (`<repo>\.claude\worktrees\<name>`, which works after the folder is gone)
//! or by its `.git` file, which names `<repo>\.git\worktrees\<name>`.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use navak_core::model::{HiddenReason, Project};
use navak_store::ProjectActivity;

/// The largest `.git` file that is read; a real one is one short line.
const MAX_GIT_FILE: u64 = 4 << 10;

/// What is known about one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    /// The repository a worktree belongs to; `None` when the folder is its
    /// own project.
    pub parent: Option<String>,
    /// Why the folder is noise; `None` for a real project.
    pub hidden: Option<HiddenReason>,
}

/// Decides about folders, remembering each answer until [`Self::clear`].
#[derive(Debug, Clone)]
pub struct FolderCache {
    /// Temporary roots, lower case with `\` separators and no trailing one.
    temp_roots: Vec<String>,
    folders: HashMap<String, Folder>,
}

impl FolderCache {
    /// A cache that treats the system's temporary folders as noise:
    /// `%TEMP%`, `%TMP%`, `%LOCALAPPDATA%\Temp` and [`std::env::temp_dir`].
    pub fn system() -> Self {
        let mut roots: Vec<PathBuf> = ["TEMP", "TMP"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            roots.push(PathBuf::from(local).join("Temp"));
        }
        roots.push(std::env::temp_dir());
        Self::with_temp_roots(roots)
    }

    /// A cache with these temporary roots only (tests).
    pub fn with_temp_roots(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut temp_roots: Vec<String> = roots
            .into_iter()
            .map(|root| key(&root.to_string_lossy()))
            .filter(|root| !root.is_empty())
            .collect();
        temp_roots.sort();
        temp_roots.dedup();
        Self {
            temp_roots,
            folders: HashMap::new(),
        }
    }

    /// Apply the ordinary temporary/scratch exclusions to an already checked,
    /// existing local project. A caller that cannot follow worktree pointers
    /// must reject ambiguous worktrees itself.
    pub fn visible_plain_project_name(&self, path: &str) -> bool {
        claude_worktree_parent(path).is_none() && noise_reason(path, &self.temp_roots).is_none()
    }

    /// Forgets every answer: folders may have been deleted or turned into
    /// worktrees since.
    pub fn clear(&mut self) {
        self.folders.clear();
    }

    /// What `path` is. Reads the disk on the first call for a path only.
    pub fn folder(&mut self, path: &str) -> &Folder {
        let temp_roots = &self.temp_roots;
        self.folders
            .entry(key(path))
            .or_insert_with(|| classify(path, temp_roots))
    }
}

/// The cache key: lower case, `\` separators, no trailing separator.
fn key(path: &str) -> String {
    let mut key = path.replace('/', "\\").to_lowercase();
    while key.len() > 1 && key.ends_with('\\') {
        key.pop();
    }
    key
}

fn classify(path: &str, temp_roots: &[String]) -> Folder {
    let parent = worktree_parent(path);
    let project = parent.as_deref().unwrap_or(path);
    Folder {
        hidden: hidden_reason(project, temp_roots),
        parent,
    }
}

fn hidden_reason(path: &str, temp_roots: &[String]) -> Option<HiddenReason> {
    noise_reason(path, temp_roots)
        .or_else(|| (!Path::new(path).is_dir()).then_some(HiddenReason::Missing))
}

fn noise_reason(path: &str, temp_roots: &[String]) -> Option<HiddenReason> {
    let key = key(path);
    let under = |root: &String| {
        key == *root
            || key
                .strip_prefix(root.as_str())
                .is_some_and(|rest| rest.starts_with('\\'))
    };
    let parts = || key.split('\\').filter(|part| !part.is_empty());
    // `tempfile` names its folders `.tmpXXXXXX`; they are test runs wherever
    // they were made.
    if temp_roots.iter().any(under) || parts().any(|part| part.starts_with(".tmp")) {
        return Some(HiddenReason::Temporary);
    }
    // Claude's desktop app gives each quick chat a folder of its own here.
    if parts().any(|part| part == "scratch-workspaces") {
        return Some(HiddenReason::Scratch);
    }
    None
}

/// The repository `path` is a worktree of, spelled with the separators of
/// `path`; `None` for a folder that is not a worktree.
pub fn worktree_parent(path: &str) -> Option<String> {
    claude_worktree_parent(path).or_else(|| git_file_parent(path))
}

/// `<repo>\.claude\worktrees\<name>[\...]` gives `<repo>`, whether the
/// worktree still exists or not.
fn claude_worktree_parent(path: &str) -> Option<String> {
    let parts: Vec<(usize, &str)> = path
        .split(['\\', '/'])
        .scan(0usize, |at, part| {
            let start = *at;
            *at += part.len() + 1;
            Some((start, part))
        })
        .collect();
    parts.windows(3).find_map(|w| {
        let [(start, claude), (_, worktrees), (_, name)] = w else {
            return None;
        };
        let found = claude.eq_ignore_ascii_case(".claude")
            && worktrees.eq_ignore_ascii_case("worktrees")
            && !name.is_empty();
        // `start` is past the separator before `.claude`.
        let repo = path.get(..start.checked_sub(1)?)?;
        (found && !repo.is_empty()).then(|| repo.to_owned())
    })
}

/// A `.git` file that reads `gitdir: <repo>/.git/worktrees/<name>` gives
/// `<repo>`. Submodules (`.git/modules/...`) are their own projects.
fn git_file_parent(path: &str) -> Option<String> {
    // A session may run in a subdirectory of a linked worktree. Stop at
    // the first repository so a submodule or nested checkout stays separate.
    let file = Path::new(path)
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|marker| marker.exists())?;
    if !file.is_file() {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(&file)
        .ok()?
        .take(MAX_GIT_FILE)
        .read_to_string(&mut text)
        .ok()?;
    let gitdir = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?;
    let gitdir = Path::new(gitdir.trim());
    let worktrees = gitdir.parent()?;
    let dot_git = worktrees.parent()?;
    if !worktrees
        .file_name()?
        .to_str()?
        .eq_ignore_ascii_case("worktrees")
        || !dot_git.file_name()?.to_str()?.eq_ignore_ascii_case(".git")
    {
        return None;
    }
    let repo = dot_git.parent()?;
    let repo = if repo.is_absolute() {
        repo.to_owned()
    } else {
        std::fs::canonicalize(file.parent()?.join(repo)).ok()?
    };
    let repo = repo.to_string_lossy();
    let repo = repo.strip_prefix(r"\\?\UNC\").map_or_else(
        || repo.strip_prefix(r"\\?\").unwrap_or(&repo).to_owned(),
        |share| format!(r"\\{share}"),
    );
    let sep = if path.contains('\\') || !path.contains('/') {
        '\\'
    } else {
        '/'
    };
    Some(repo.replace(['\\', '/'], &sep.to_string()))
}

/// Projects as the list shows them: hidden ones marked, names that two
/// visible projects share told apart by their parent folder, the newest
/// activity first.
pub fn present(rows: Vec<ProjectActivity>, cache: &mut FolderCache) -> Vec<Project> {
    let mut projects: Vec<Project> = rows
        .into_iter()
        .map(|row| {
            let mut project = row.project;
            project.hidden = cache.folder(&project.path).hidden;
            project
        })
        .collect();
    Project::qualify_names(&mut projects);
    projects
}

/// The projects whose sessions belong to another one: each worktree project
/// with the repository it belongs to.
pub fn moves(rows: &[ProjectActivity], cache: &mut FolderCache) -> Vec<(Project, String)> {
    let mut names: HashMap<_, _> = rows
        .iter()
        .map(|row| (key(&row.project.path), row.project.path.clone()))
        .collect();
    rows.iter()
        .filter_map(|row| {
            let parent = cache.folder(&row.project.path).parent.clone()?;
            let stored = names.entry(key(&parent)).or_insert(parent);
            Some((row.project.clone(), stored.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use navak_core::model::ProjectId;

    use super::*;

    fn row(id: i64, path: &str, at: i64) -> ProjectActivity {
        ProjectActivity {
            project: Project {
                id: ProjectId(id),
                path: path.to_owned(),
                name: path
                    .rsplit(['\\', '/'])
                    .find(|p| !p.is_empty())
                    .unwrap_or(path)
                    .to_owned(),
                hidden: None,
            },
            sessions: 1,
            last_activity_at: at,
        }
    }

    fn real_dir(root: &Path, rel: &str) -> String {
        let dir = root.join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn a_claude_worktree_should_belong_to_its_repository_even_when_deleted() {
        assert_eq!(
            worktree_parent(r"C:\Projects\navak\.claude\worktrees\agent-1"),
            Some(r"C:\Projects\navak".to_owned())
        );
        assert_eq!(
            worktree_parent(r"C:\Projects\navak\.claude\worktrees\agent-1\crates\x"),
            Some(r"C:\Projects\navak".to_owned())
        );
        assert_eq!(worktree_parent(r"C:\Projects\navak\.claude"), None);
    }

    #[test]
    fn a_git_file_worktree_should_belong_to_the_repository_it_names() {
        let root = tempfile::tempdir().unwrap();
        let repo = real_dir(root.path(), "repo");
        let tree = real_dir(root.path(), "elsewhere/swift-meadow");
        let gitdir = format!("{}/.git/worktrees/swift-meadow", repo.replace('\\', "/"));
        std::fs::write(Path::new(&tree).join(".git"), format!("gitdir: {gitdir}\n")).unwrap();
        let sub = real_dir(root.path(), "repo/vendor/lib");
        std::fs::write(
            Path::new(&sub).join(".git"),
            "gitdir: ../../.git/modules/lib\n",
        )
        .unwrap();

        let nested = real_dir(Path::new(&tree), "src/nested");
        assert_eq!(worktree_parent(&nested), Some(repo.clone()));
        assert_eq!(worktree_parent(&tree), Some(repo));
        assert_eq!(
            worktree_parent(&sub),
            None,
            "a submodule is its own project"
        );
    }

    #[test]
    fn temporary_scratch_and_missing_folders_should_be_hidden() {
        let root = tempfile::Builder::new()
            .prefix("navak-folders-")
            .tempdir()
            .unwrap();
        let temp = real_dir(root.path(), "Temp");
        let real = real_dir(root.path(), "Projects/docpilot");
        let mut cache = FolderCache::with_temp_roots([PathBuf::from(&temp)]);
        let tmp_run = real_dir(root.path(), "Projects/.tmpNargmr");
        let scratch = real_dir(
            root.path(),
            r"claude-data\scratch-workspaces\a\b\scratch-2026-11-07-ae4a7f",
        );
        let gone = root
            .path()
            .join("Projects/deleted")
            .to_string_lossy()
            .into_owned();

        let hidden: Vec<_> = [format!(r"{temp}\x\work"), tmp_run, scratch, gone, real]
            .iter()
            .map(|path| cache.folder(path).hidden)
            .collect();

        assert_eq!(
            hidden,
            [
                Some(HiddenReason::Temporary),
                Some(HiddenReason::Temporary),
                Some(HiddenReason::Scratch),
                Some(HiddenReason::Missing),
                None,
            ]
        );
    }

    #[test]
    fn present_should_name_shared_folders_by_their_parent_and_mark_missing_folders() {
        let root = tempfile::Builder::new()
            .prefix("navak-folders-")
            .tempdir()
            .unwrap();
        let a = real_dir(root.path(), "clients/bot");
        let b = real_dir(root.path(), "games/bot");
        let gone = root.path().join("gone/bot").to_string_lossy().into_owned();
        let own_gone = root
            .path()
            .join("mine/started")
            .to_string_lossy()
            .into_owned();
        let mut cache = FolderCache::with_temp_roots([]);

        let projects = present(
            vec![
                row(1, &a, 30),
                row(2, &b, 20),
                row(3, &gone, 10),
                row(4, &own_gone, 5),
            ],
            &mut cache,
        );

        let shown: Vec<_> = projects
            .iter()
            .map(|p| (p.name.as_str(), p.hidden))
            .collect();
        assert_eq!(
            shown,
            [
                ("bot (clients)", None),
                ("bot (games)", None),
                ("bot", Some(HiddenReason::Missing)),
                ("started", Some(HiddenReason::Missing)),
            ]
        );
    }

    #[test]
    fn the_list_of_3000_sessions_in_400_folders_should_take_under_50_ms_after_the_first() {
        let root = tempfile::tempdir().unwrap();
        let folders: Vec<String> = (0..400)
            .map(|n| match n % 4 {
                0 => real_dir(root.path(), &format!("p{n}")),
                1 => format!(r"C:\Projects\p{n}\.claude\worktrees\w{n}"),
                2 => root
                    .path()
                    .join(format!("gone{n}"))
                    .to_string_lossy()
                    .into_owned(),
                _ => real_dir(root.path(), &format!(r"Temp\.tmp{n}\work")),
            })
            .collect();
        let records: Vec<_> = (0..3000)
            .map(|n| navak_store::HistoryRecord {
                agent: navak_core::model::AgentKind::Claude,
                agent_session_id: format!("s{n}"),
                cwd: folders[n % folders.len()].clone(),
                title: String::new(),
                created_at: n as i64,
                last_activity_at: n as i64,
                transcript_path: format!(r"C:\h\s{n}.jsonl"),
                transcript_mtime: n as i64,
                transcript_size: 1,
            })
            .collect();
        let mut db = navak_store::Db::open_in_memory().unwrap();
        db.import_history(&records).unwrap();
        let mut cache = FolderCache::with_temp_roots([root.path().join("Temp")]);
        let first = std::time::Instant::now();
        let projects = present(db.projects_with_activity().unwrap(), &mut cache);
        let first = first.elapsed();

        let warm = std::time::Instant::now();
        let again = present(db.projects_with_activity().unwrap(), &mut cache);
        let warm = warm.elapsed();

        eprintln!("400 folders, 3000 sessions: first {first:?}, after {warm:?}");
        assert_eq!((projects.len(), again), (400, projects));
        assert!(warm < std::time::Duration::from_millis(50), "{warm:?}");
    }

    #[test]
    fn moves_should_name_the_repository_of_each_worktree_project() {
        let mut cache = FolderCache::with_temp_roots([]);
        let rows = [
            row(1, r"C:\Projects\navak", 2),
            row(2, "C:/projects/navak/.claude/worktrees/agent-1", 1),
        ];

        let moves: Vec<_> = moves(&rows, &mut cache)
            .into_iter()
            .map(|(p, to)| (p.id, to))
            .collect();

        assert_eq!(moves, [(ProjectId(2), r"C:\Projects\navak".to_owned())]);
    }
}

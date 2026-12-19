//! Navak's own folders, kept from an agent's tools.
//!
//! An agent that may run anything unasked (Claude Code's `bypassPermissions`, Codex's
//! `full-access`) could otherwise weaken the outbox for every later session by editing
//! Navak's own files: `config.toml` (`[outbox] enabled`, `unknown_when_unasked`), the tool
//! rules, `mcp.toml`, `acp-agents.json`, the hook's settings file, or the outbox database.
//! So a call that writes into Navak's settings or data folder, or a shell command that names
//! one of them, needs the owner in every mode (`permission_gate`).
//!
//! The places in the data folder where agents work ([`AGENT_AREAS`]: the session worktrees,
//! the attachments and pictures given to them) are not Navak's state and are left out: an
//! agent edits files in its worktree like in any project. The git folders of those worktrees
//! stay guarded ([`covers_git_internals`]).
//!
//! The check reads paths and command text, so it is a heuristic like the classifier, not a
//! wall: a command that builds the path at run time (`$a$b`, a script that writes the file,
//! a build script) is not seen here. See `docs/DEBT.md`.

use std::path::{Component, Path, PathBuf};

use navak_core::paths::{HOME_OVERRIDE_ENV, Paths};

/// Folders of the data folder where agents work, not Navak's state: the session worktrees
/// (`navak_git::WORKTREES_DIR`), and the attachments, feed pictures and Codex's copies of
/// them (`engine.rs`, `ManagerConfig`).
const AGENT_AREAS: [&str; 4] = [
    navak_git::WORKTREES_DIR,
    "attachments",
    "feed-images",
    "codex-inputs",
];

/// Navak's own folders, as the gate compares them. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub(crate) struct Protected {
    /// Every folder, as [`normalize`] writes a path: lower case, `/`, no trailing `/`.
    roots: Vec<String>,
    /// The agents' areas inside them ([`AGENT_AREAS`]), written the same way.
    areas: Vec<String>,
    /// Words that name a folder in a command whatever the variable or drive in front:
    /// the folders without their drive (`/users/x/appdata/roaming/navak` also matches
    /// `/c/users/...` of Git Bash), from the user's home (`/appdata/roaming/navak`), from
    /// the variable that holds their parent (`appdata/navak`), and `navak_home`; each with
    /// the tails after it that lead into an agents' area (`/worktrees`).
    words: Vec<(String, Vec<String>)>,
}

/// The tails after a word for the data folder that lead into an agents' area.
fn area_tails(prefix: &str) -> Vec<String> {
    AGENT_AREAS
        .iter()
        .map(|area| format!("{prefix}/{area}"))
        .collect()
}

impl Protected {
    /// The folders of `paths`, settings and data, and where each resolves through links. The
    /// root `NAVAK_HOME` puts both under is not one of them: nothing of Navak's lies beside
    /// them, and a project may (a test engine's work folder does). The environment is read
    /// now.
    pub(crate) fn of(paths: &Paths) -> Self {
        let dirs: Vec<PathBuf> = vec![
            paths.config_dir().to_path_buf(),
            paths.data_dir().to_path_buf(),
        ];
        let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        let home_set = env(HOME_OVERRIDE_ENV).is_some();
        let parents: Vec<(String, PathBuf)> = [
            "APPDATA",
            "LOCALAPPDATA",
            "USERPROFILE",
            "HOME",
            "TEMP",
            "TMP",
        ]
        .into_iter()
        .filter_map(|name| env(name).map(|v| (name.to_ascii_lowercase(), PathBuf::from(v))))
        .collect();
        let homes: Vec<String> = ["USERPROFILE", "HOME"]
            .into_iter()
            .filter_map(env)
            .map(|v| normalize(&PathBuf::from(v).to_string_lossy()))
            .collect();
        let mut this = Self::default();
        for (n, dir) in dirs.into_iter().enumerate() {
            let data = n == 1;
            let tails = if data { area_tails("") } else { Vec::new() };
            let mut forms = vec![dir.clone()];
            if let Ok(real) = std::fs::canonicalize(&dir) {
                forms.push(real);
            }
            for form in forms {
                let root = normalize(&form.to_string_lossy());
                if root.is_empty() {
                    continue;
                }
                this.words
                    .push((without_drive(&root).to_owned(), tails.clone()));
                for home in &homes {
                    if let Some(rest) = root.strip_prefix(home.as_str())
                        && rest.starts_with('/')
                    {
                        this.words.push((rest.to_owned(), tails.clone()));
                    }
                }
                for (name, parent) in &parents {
                    let parent = normalize(&parent.to_string_lossy());
                    if let Some(rest) = root.strip_prefix(parent.as_str())
                        && rest.starts_with('/')
                    {
                        this.words.push((format!("{name}{rest}"), tails.clone()));
                    }
                }
                if data {
                    this.areas
                        .extend(AGENT_AREAS.iter().map(|area| format!("{root}/{area}")));
                }
                this.roots.push(root);
            }
        }
        if home_set {
            this.words
                .push(("navak_home".to_owned(), area_tails("/data")));
        }
        this.roots.sort();
        this.roots.dedup();
        this.areas.sort();
        this.areas.dedup();
        this.words.retain(|(w, _)| w.len() > 1);
        this.words.sort();
        this.words.dedup();
        this
    }

    /// The folders under `root`, for tests.
    #[cfg(test)]
    pub(crate) fn under(root: &Path) -> Self {
        let paths = Paths::under(root);
        let mut this = Self::default();
        for (n, dir) in [paths.config_dir(), paths.data_dir()]
            .into_iter()
            .enumerate()
        {
            let root = normalize(
                &std::path::absolute(dir)
                    .unwrap_or_default()
                    .to_string_lossy(),
            );
            let tails = if n == 1 { area_tails("") } else { Vec::new() };
            if n == 1 {
                this.areas
                    .extend(AGENT_AREAS.iter().map(|area| format!("{root}/{area}")));
            }
            this.words.push((without_drive(&root).to_owned(), tails));
            this.roots.push(root);
        }
        this
    }

    /// Whether `path`, taken from `cwd` when relative, is one of the folders or inside one,
    /// as written or through the links of its existing part.
    pub(crate) fn covers_path(&self, path: &str, cwd: &str) -> bool {
        if self.roots.is_empty() {
            return false;
        }
        let path = git_bash_drive(path);
        let joined = Path::new(cwd).join(Path::new(&path));
        let lexical = lexical(&joined);
        if self.inside(&normalize(&lexical.to_string_lossy())) {
            return true;
        }
        // A link inside the project may lead into Navak's folders: the deepest part that
        // exists is resolved and the rest put back on it.
        let mut existing = lexical.as_path();
        let mut rest = Vec::new();
        while !existing.exists() {
            let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                return false;
            };
            rest.push(name.to_owned());
            existing = parent;
        }
        let Ok(mut real) = std::fs::canonicalize(existing) else {
            return false;
        };
        for name in rest.iter().rev() {
            real.push(name);
        }
        self.inside(&normalize(&real.to_string_lossy()))
    }

    /// Whether a command's text names one of the folders: by path, from the home folder, or
    /// through the variable that holds it. Quotes and the escapes of the shells are left out
    /// first, and the case is ignored.
    pub(crate) fn named_in(&self, text: &str) -> bool {
        if self.words.is_empty() {
            return false;
        }
        let plain: String = text
            .chars()
            .filter(|c| {
                !matches!(
                    c,
                    '"' | '\'' | '`' | '^' | '%' | '$' | '{' | '}' | '(' | ')'
                )
            })
            .map(|c| if c == '\\' { '/' } else { c })
            .collect::<String>()
            .to_lowercase();
        let plain = collapse_slashes(&plain);
        self.words
            .iter()
            .any(|(word, tails)| contains_word(&plain, word, tails))
    }

    /// Compare a pinned canonical directory without resolving any Git pointers.
    pub(crate) fn covers_pinned(&self, canonical: &str) -> bool {
        let path = normalize(canonical);
        self.inside(&path) || path.split('/').any(|part| part == ".git")
    }

    fn inside(&self, path: &str) -> bool {
        let under = |root: &String| {
            path == root
                || path
                    .strip_prefix(root.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        self.roots.iter().any(under) && !self.areas.iter().any(under)
    }
}

/// Settings of git that make a later git command run a program, named in a command
/// (`git config core.hooksPath h`, `git -c alias.x=!sh ...`).
const GIT_RUNNING_KEYS: [&str; 3] = ["core.hookspath", "core.fsmonitor", "core.sshcommand"];

/// Whether `path`, taken from `cwd` when relative, is a part of a repository's git folder
/// that makes later git commands run code or change what they do: its hooks, its `config`
/// (and `config.worktree`), `info/attributes`; in `.git`, in `.git/worktrees/<name>`, or in
/// the folder a `.git` file of `cwd` or above it points to (a worktree, a separate git dir).
///
/// A "safe" `git commit` runs whatever hook is there: written by an agent, it would run
/// without anyone asked. Hooks that were there before the session are trusted.
pub(crate) fn covers_git_internals(path: &str, cwd: &str) -> bool {
    let joined = lexical(&Path::new(cwd).join(Path::new(&git_bash_drive(path))));
    let mut forms = vec![normalize(&joined.to_string_lossy())];
    if let Some(real) = resolved(&joined) {
        forms.push(normalize(&real.to_string_lossy()));
    }
    let git_dirs = pointed_git_dirs(Path::new(cwd));
    forms.iter().any(|form| {
        let parts: Vec<&str> = form.split('/').collect();
        let in_dot_git = parts
            .iter()
            .enumerate()
            .any(|(i, part)| *part == ".git" && git_internal(&parts[i + 1..]));
        in_dot_git
            || git_dirs.iter().any(|dir| {
                form.strip_prefix(dir.as_str())
                    .and_then(|rest| rest.strip_prefix('/'))
                    .is_some_and(|rest| git_internal(&rest.split('/').collect::<Vec<_>>()))
            })
    })
}

/// Whether the parts after a git folder name what [`covers_git_internals`] guards.
fn git_internal(rest: &[&str]) -> bool {
    match rest {
        ["hooks", ..] | ["config" | "config.worktree"] | ["info", "attributes"] => true,
        ["worktrees", _, tail @ ..] => git_internal(tail),
        _ => false,
    }
}

/// The git folders `.git` files of `cwd` and the folders above it point to, with their
/// common folder (`commondir`), normalized.
fn pointed_git_dirs(cwd: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for dir in cwd.ancestors().take(32) {
        let dot_git = dir.join(".git");
        if !dot_git.is_file() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&dot_git) else {
            continue;
        };
        let Some(target) = text.lines().find_map(|l| l.trim().strip_prefix("gitdir:")) else {
            continue;
        };
        let git_dir = lexical(&dir.join(target.trim()));
        if let Ok(common) = std::fs::read_to_string(git_dir.join("commondir")) {
            found.push(normalize(
                &lexical(&git_dir.join(common.trim())).to_string_lossy(),
            ));
        }
        found.push(normalize(&git_dir.to_string_lossy()));
    }
    found
}

/// Whether a command's text names a part of a git folder [`covers_git_internals`] guards
/// (`.git/hooks/pre-commit`, `.git\config`), or sets a git setting that runs a program
/// (`core.hooksPath`, `core.fsmonitor`, `core.sshCommand`, an alias). Reading them by
/// command is asked about too: the text does not tell reading from writing.
pub(crate) fn git_internals_named(text: &str) -> bool {
    let plain: String = text
        .chars()
        .filter(|c| !matches!(c, '"' | '\'' | '`' | '^'))
        .map(|c| if c == '\\' { '/' } else { c })
        .collect::<String>()
        .to_lowercase();
    let plain = collapse_slashes(&plain);
    let named_path = plain.match_indices(".git/").any(|(at, _)| {
        let rest: Vec<&str> = plain[at + 5..]
            .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '>' | '<'))
            .next()
            .unwrap_or_default()
            .split('/')
            .collect();
        git_internal(&rest) || matches!(rest.as_slice(), ["hooks"] | ["worktrees", ..])
    });
    let named_key = GIT_RUNNING_KEYS.iter().any(|key| plain.contains(key));
    let alias = plain.contains("git")
        && plain.match_indices("alias.").any(|(at, _)| {
            plain[..at]
                .chars()
                .next_back()
                .is_none_or(|c| c.is_whitespace() || c == '=')
        });
    named_path || named_key || alias
}

/// `path` resolved through the links of its deepest existing part, the rest put back on it.
fn resolved(path: &Path) -> Option<PathBuf> {
    let mut existing = path;
    let mut rest = Vec::new();
    while !existing.exists() {
        rest.push(existing.file_name()?.to_owned());
        existing = existing.parent()?;
    }
    let mut real = std::fs::canonicalize(existing).ok()?;
    for name in rest.iter().rev() {
        real.push(name);
    }
    Some(real)
}

/// `path` in one written form: lower case, `/` between parts, no repeated or trailing `/`,
/// no `\\?\` prefix.
fn normalize(path: &str) -> String {
    let unified = path.replace('\\', "/").to_lowercase();
    let unified = unified.strip_prefix("//?/").unwrap_or(&unified).to_owned();
    let collapsed = collapse_slashes(&unified);
    collapsed.trim_end_matches('/').to_owned()
}

fn collapse_slashes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_slash = false;
    for c in text.chars() {
        if c == '/' && last_slash {
            continue;
        }
        last_slash = c == '/';
        out.push(c);
    }
    out
}

/// `c:/users/x` without `c:`.
fn without_drive(root: &str) -> &str {
    let bytes = root.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        &root[2..]
    } else {
        root
    }
}

/// Git Bash's `/c/users/x` as `c:/users/x`; any other path as it is.
fn git_bash_drive(path: &str) -> String {
    let unified = path.replace('\\', "/");
    let bytes = unified.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b'/'
        && cfg!(windows)
    {
        return format!("{}:{}", char::from(bytes[1]), &unified[2..]);
    }
    unified
}

/// `path` with `.` and `..` resolved by their names alone.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether a path ends at `at` in `text`: nothing of a longer name right after it.
fn ends_name(text: &str, at: usize) -> bool {
    text[at..]
        .chars()
        .next()
        .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')))
}

/// Whether `word` stands in `text` as a whole path: nothing of a longer name right after it,
/// and none of `tails` (the ways into an agents' area) right after it either.
fn contains_word(text: &str, word: &str, tails: &[String]) -> bool {
    let mut from = 0;
    while let Some(at) = text[from..].find(word) {
        let end = from + at + word.len();
        let into_area = tails.iter().any(|tail| {
            text[end..].starts_with(tail.as_str()) && ends_name(text, end + tail.len())
        });
        if ends_name(text, end) && !into_area {
            return true;
        }
        from = from + at + word.len().max(1);
        if from >= text.len() {
            break;
        }
        while !text.is_char_boundary(from) {
            from += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guarded() -> (tempfile::TempDir, Protected) {
        let dir = tempfile::tempdir().unwrap();
        let protected = Protected::under(dir.path());
        (dir, protected)
    }

    #[test]
    fn a_path_into_navaks_folders_should_be_covered_however_it_is_written() {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("home");
        let protected = Protected::under(&home);
        let root = home.display().to_string();
        let config = format!("{root}\\config\\config.toml");
        let upper = config.to_uppercase();
        let project = base.path().join("project").display().to_string();
        for path in [
            config.as_str(),
            upper.as_str(),
            &format!("{root}/data/navak.db"),
            "../home/config/tool-rules.toml",
            "..\\home\\data\\..\\config\\mcp.toml",
            "../home/config",
        ] {
            assert!(protected.covers_path(path, &project), "{path}");
        }
        for path in ["src/main.rs", "../home-other/x", "../homes/config.toml"] {
            assert!(!protected.covers_path(path, &project), "{path}");
        }
    }

    #[test]
    fn a_command_naming_navaks_folders_should_be_seen_in_every_shell_form() {
        let (dir, protected) = guarded();
        let root = dir.path().display().to_string();
        let posix = root.replace('\\', "/");
        let bash_drive = format!("/{}{}", posix[..1].to_lowercase(), &posix[2..]);
        for command in [
            format!("echo x > \"{root}\\config\\config.toml\""),
            format!("sed -i s/deny/allow/ {posix}/config/config.toml"),
            format!("rm {bash_drive}/data/navak.db"),
            format!("Set-Content -Path '{}\\DATA\\x' x", root.to_uppercase()),
        ] {
            assert!(protected.named_in(&command), "{command}");
        }
        for command in ["git status", "cargo test", &format!("ls {posix}-other")] {
            assert!(!protected.named_in(command), "{command}");
        }
    }
}

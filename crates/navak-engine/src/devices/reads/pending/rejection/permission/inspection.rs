//! Narrow a gate-approved Codex command to local inspection. Outbox 'safe'
//! describes network effects and also includes writes and build commands.
use super::*;
use crate::permission_gate::{OutboxGate, PhonePolicy};
use navak_outbox::{Class, CommandWords, Verdict};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    command: String,
    cwd: String,
    command_actions: Option<Vec<Action>>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum Action {
    ListFiles {
        command: String,
        path: Option<String>,
    },
    Unknown {
        command: String,
    },
}

pub(super) struct Review {
    pub(super) confirmation: &'static str,
    pub(super) policy: PhonePolicy,
    pub(super) pins: Pins,
}

type Folder = (navak_files::HeldRoot, Vec<navak_files::HeldRoot>);
type FolderId = (PathBuf, [u8; 24], Vec<[u8; 24]>);

#[derive(Serialize, PartialEq)]
pub(super) struct Objects {
    folders: Vec<FolderId>,
    shell: Option<[u8; 24]>,
}

pub(super) struct Pins {
    held: Vec<Folder>,
    shell: Option<navak_files::PinnedLocalFile>,
}

// A more distant worktree pointer can describe protected Git paths even when
// a nearer repository is present. Refuse that topology without opening the pointer.
fn hold_permission_folder(
    folders: &navak_sessions::folders::FolderCache,
    name: &str,
) -> Option<Folder> {
    let (directory, nearest) = hold_visible_folder(folders, name)?;
    let mut markers = Vec::new();
    if let Some(marker) = nearest {
        let marker_path = marker.launch_path().ok()?;
        markers.push(marker);
        for ancestor in marker_path.parent()?.ancestors().skip(1) {
            match navak_files::Root::pin_local_dir(&ancestor.join(".git")) {
                Ok(marker) => markers.push(marker),
                Err(navak_files::Error::NotFound) => {}
                Err(_) => return None,
            }
        }
    }
    Some((directory, markers))
}

fn folder_id((directory, markers): &Folder) -> Option<FolderId> {
    let markers = markers
        .iter()
        .map(|marker| marker.identity())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    Some((
        directory.launch_path().ok()?,
        directory.identity().ok()?,
        markers,
    ))
}

impl Pins {
    pub(super) fn objects(&self) -> Option<Objects> {
        Some(Objects {
            folders: self.held.iter().map(folder_id).collect::<Option<_>>()?,
            shell: self.shell.as_ref().map(|f| f.identity()).transpose().ok()?,
        })
    }

    pub(super) fn current(&self, reviewed: &Objects) -> bool {
        let folders = navak_sessions::folders::FolderCache::system();
        // Re-discover the nearest marker, including previously absent markers.
        // The original checked handles remain open through adapter delivery.
        reviewed.folders.iter().all(|expected| {
            expected
                .0
                .to_str()
                .and_then(|path| hold_permission_folder(&folders, path))
                .as_ref()
                .and_then(folder_id)
                .as_ref()
                == Some(expected)
        }) && self.shell.as_ref().is_none_or(|f| f.check_plain().is_ok())
            && self.objects().as_ref() == Some(reviewed)
    }
}

fn directory(project: &Path, cwd: &Path, value: &str) -> Option<PathBuf> {
    let path = cwd.join(value);
    let relative = path.strip_prefix(project).ok()?;
    for part in relative.components() {
        let std::path::Component::Normal(name) = part else {
            return None;
        };
        let name = name.to_str()?;
        if name.starts_with('.') || navak_files::RelPath::parse(name).is_err() {
            return None;
        }
    }
    Some(path)
}

// The classifier supplies words after shell quote removal. Only documented
// read-only flags are options; all path operands must subsequently be pinned.
fn operands(words: &CommandWords) -> Option<Vec<&str>> {
    if !words.env.is_empty() || words.args.iter().any(|a| a.dynamic) {
        return None;
    }
    let args: Vec<_> = words.args.iter().map(|a| a.text.as_str()).collect();
    let (args, flags): (&[&str], &[&str]) = match (words.program.as_str(), args.as_slice()) {
        ("git", ["status", tail @ ..]) => (
            tail,
            &[
                "-s",
                "-sb",
                "-b",
                "--short",
                "--branch",
                "--porcelain",
                "--porcelain=v1",
            ],
        ),
        ("git", ["ls-files", tail @ ..]) => (tail, &["--cached", "--stage"]),
        ("ls" | "dir", args) => (args, &["-l", "-a", "-la", "-al", "-1"]),
        ("get-childitem" | "gci", args) => (
            args,
            &["-path", "-literalpath", "-name", "-directory", "-file"],
        ),
        ("rg", ["--files", tail @ ..]) => (tail, &[]),
        ("pwd" | "get-location", []) => return Some(Vec::new()),
        ("echo" | "write-output", args) if args.iter().all(|s| !s.starts_with('-')) => {
            return Some(Vec::new());
        }
        _ => return None,
    };
    let mut paths = Vec::new();
    for &arg in args {
        let powershell = matches!(words.program.as_str(), "get-childitem" | "gci");
        if arg == "--"
            || flags.contains(&arg)
            || (powershell && flags.iter().any(|flag| flag.eq_ignore_ascii_case(arg)))
        {
            continue;
        }
        if arg.starts_with('-') || arg.starts_with('/') || arg.is_empty() {
            return None;
        }
        paths.push(arg);
    }
    Some(paths)
}

// Accept only complete literal words. The wrapper spelling is independent of
// the script: an escape must never change the operand that is pinned.
fn literal_arguments(line: &str, words: &CommandWords) -> bool {
    let line = line.trim_matches([' ', '\t']);
    let (name, mut tail) = line.split_once([' ', '\t']).unwrap_or((line, ""));
    if !name.eq_ignore_ascii_case(&words.program) {
        return false;
    }
    for arg in &words.args {
        tail = tail.trim_start_matches([' ', '\t']);
        let text = arg.text.as_str();
        if arg.dynamic || text.contains(['\'', '"']) || text.is_empty() {
            return false;
        }
        let rest = match tail.chars().next() {
            Some(quote @ ('\'' | '"')) if !text.ends_with('\\') => tail[1..]
                .strip_prefix(text)
                .and_then(|rest| rest.strip_prefix(quote)),
            _ if !text.contains([' ', '\t']) => tail.strip_prefix(text),
            _ => None,
        };
        let Some(rest) = rest else { return false };
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return false;
        }
        tail = rest;
    }
    tail.trim_matches([' ', '\t']).is_empty()
}

fn plain_commands(command: &str, verdict: &Verdict, wrapper: Option<&str>) -> bool {
    // Outbox classification intentionally ignores some local redirects. Do
    // not admit shell control syntax or a different reading of escapes.
    !command.is_empty()
        && command.chars().all(|c| {
            c.is_alphanumeric()
                || " ./_-'\"=:\n\r\t".contains(c)
                || (wrapper.is_some() && c == '\\')
        })
        && !command.ends_with('\r')
        && !command.replace("\r\n", "\n").contains('\r')
        && verdict.parts.len() == command.lines().count()
        && verdict
            .parts
            .iter()
            .zip(command.lines())
            .all(|(part, line)| {
                part.class == Class::Safe
                    && part.via.iter().map(String::as_str).eq(wrapper)
                    && part
                        .command
                        .as_ref()
                        .is_some_and(|words| literal_arguments(line, words))
            })
}

// Codex represents an installed PowerShell as a quoted executable and a single
// quoted -Command argument. The classifier still receives the entire command.
type ShellScript<'a> = (
    &'a str,
    Option<(&'static str, navak_files::PinnedLocalFile)>,
);

fn script(command: &str) -> Option<ShellScript<'_>> {
    let Some(quoted) = command.strip_prefix('"') else {
        return Some((command, None));
    };
    let (exe, tail) = quoted.split_once("\" -Command '")?;
    if !exe
        .chars()
        .all(|c| c.is_alphanumeric() || " ._-:\\/".contains(c))
    {
        return None;
    }
    let body = tail.strip_suffix('\'')?;
    if body.contains('\'') {
        return None;
    }
    for (env, rel, name) in [
        ("ProgramFiles", r"PowerShell\7\pwsh.exe", "pwsh"),
        (
            "SystemRoot",
            r"System32\WindowsPowerShell\v1.0\powershell.exe",
            "powershell",
        ),
    ] {
        let Some(root) = std::env::var_os(env) else {
            continue;
        };
        let root = Path::new(&root);
        let installed = root.join(rel);
        let spelling = installed.to_str()?;
        if (spelling.eq_ignore_ascii_case(exe)
            || spelling.replace('\\', r"\\").eq_ignore_ascii_case(exe))
            && local_volume(root)
        {
            let file =
                navak_files::Root::pin_local_file(root, &navak_files::RelPath::parse(rel).ok()?)
                    .ok()?;
            file.check_plain().ok()?;
            return Some((body, Some((name, file))));
        }
    }
    None
}

pub(super) fn review(
    gate: &OutboxGate,
    session: &SessionId,
    row: &PhoneReview,
    agent: AgentKind,
    tool: &str,
    value: &Value,
) -> Option<Review> {
    if agent != AgentKind::Codex || tool != "commandExecution" {
        return None;
    }
    let input = Input::deserialize(value).ok()?;
    let (body, shell) = script(&input.command)?;
    let (verdict, policy) = gate.phone_command(session, &row.cwd, &input.command, body)?;
    if !plain_commands(body, &verdict, shell.as_ref().map(|(name, _)| *name)) {
        return None;
    }
    let project_path = Path::new(&row.path);
    if !local_volume(project_path) {
        return None;
    }
    let cwd = Path::new(&input.cwd);
    if !cwd.is_absolute() {
        return None;
    }
    let mut paths = std::collections::BTreeSet::from([
        project_path.to_path_buf(),
        PathBuf::from(&row.cwd),
        directory(project_path, project_path, &input.cwd)?,
    ]);
    let mut twice = policy.ask || verdict.parts.len() > 1;
    for part in &verdict.parts {
        let words = part.command.as_ref()?;
        for path in operands(words)? {
            paths.insert(directory(project_path, cwd, path)?);
        }
    }
    for action in input.command_actions.unwrap_or_default() {
        let command = match action {
            Action::ListFiles { command, path } => {
                if let Some(path) = path {
                    paths.insert(directory(project_path, cwd, &path)?);
                }
                command
            }
            Action::Unknown { command } => {
                twice = true;
                command
            }
        };
        if command != input.command && command != body && !body.lines().any(|line| line == command)
        {
            return None;
        }
    }
    // Bound the number of simultaneously pinned target directories on a single HTTP connection.
    if paths.len() > 32 {
        return None;
    }
    let folders = navak_sessions::folders::FolderCache::system();
    let project = hold_permission_folder(&folders, project_path.to_str()?)?.0;
    let canonical_project = std::fs::canonicalize(project.launch_path().ok()?).ok()?;
    let mut held = Vec::new();
    for path in paths {
        let name = path.to_str()?;
        let (directory, markers) = hold_permission_folder(&folders, name)?;
        let canonical = std::fs::canonicalize(directory.launch_path().ok()?).ok()?;
        if gate.protected_phone_directory(name)
            || gate.protected_phone_directory(canonical.to_str()?)
        {
            return None;
        }
        // Git must not discover a repository above the session project.
        if let Some(marker) = markers.first()
            && !std::fs::canonicalize(marker.launch_path().ok()?)
                .ok()?
                .starts_with(&canonical_project)
        {
            return None;
        }
        held.push((directory, markers));
    }
    Some(Review {
        confirmation: if twice { "twice" } else { "once" },
        policy,
        pins: Pins {
            held,
            shell: shell.map(|(_, file)| file),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_outbox::{RuleSet, Shell};

    #[test]
    fn phone_permission_refuses_a_git_pointer_above_a_plain_marker() {
        let scratch = tempfile::Builder::new()
            .prefix("phone-marker-")
            .tempdir()
            .unwrap();
        let sub = scratch.path().join("visible");
        std::fs::create_dir_all(sub.join(".git")).unwrap();
        let folders = navak_sessions::folders::FolderCache::with_temp_roots([]);
        let name = sub.to_str().unwrap();
        assert!(hold_permission_folder(&folders, name).is_some());
        std::fs::write(
            scratch.path().join(".git"),
            "gitdir: absent-synthetic-directory",
        )
        .unwrap();
        assert!(hold_permission_folder(&folders, name).is_none());
    }

    #[test]
    fn phone_permission_classifies_the_full_normalized_command_independently_of_hints() {
        let rules = RuleSet::builtin().unwrap();
        let body = r#"Get-ChildItem -LiteralPath "folder with spaces""#;
        let wrapped = format!(r#""C:\Program Files\PowerShell\7\pwsh.exe" -Command '{body}'"#);
        for (text, wrapper) in [(body, None), (wrapped.as_str(), Some("pwsh"))] {
            let verdict = rules.classify(text, Shell::Posix);
            assert_eq!(verdict.class, Class::Safe);
            assert!(plain_commands(body, &verdict, wrapper));
            let words = verdict.parts[0].command.as_ref().unwrap();
            assert_eq!(operands(words).unwrap(), ["folder with spaces"]);
        }
        let verdict = rules.classify(body, Shell::Posix);
        let words = verdict.parts[0].command.as_ref().unwrap();
        assert!(!literal_arguments(
            r#"Get-ChildItem -LiteralPath folder\ with\ spaces"#,
            words
        ));
        assert!(!literal_arguments(
            r#"Get-ChildItem -LiteralPath "folder with spaces"suffix"#,
            words
        ));
        // Local redirects and dynamic execution are beyond an inspection
        // permission even when the advisory action claims to list files.
        let redirect = "git status > fixture.txt";
        assert!(!plain_commands(
            redirect,
            &rules.classify(redirect, Shell::Posix),
            None
        ));
        let replace = "git restore fixture.txt";
        let verdict = rules.classify(replace, Shell::Posix);
        assert!(operands(verdict.parts[0].command.as_ref().unwrap()).is_none());
        assert!(
            Input::deserialize(&json!({"command":body,"cwd":"fixture","commandActions":[
            {"type":"listFiles","command":body,"apiKey":"fixture"}]}))
            .is_err()
        );
        assert!(
            Input::deserialize(&json!({"command":body,"cwd":"fixture","additionalPermissions":{}}))
                .is_err()
        );
    }
}

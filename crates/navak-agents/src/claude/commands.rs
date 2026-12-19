//! The slash commands and skills Claude Code would offer, read from its own
//! directories without a process.
//!
//! A live process reports only names (`system/init`), so the same reading
//! also supplies descriptions and argument hints for those names. Only the
//! CLI's directories are read: `<cwd>/.claude/{skills,commands}` and
//! `<config>/{skills,commands}`, where `<config>` is `CLAUDE_CONFIG_DIR` or
//! `~/.claude`. Plugin and built-in commands have no such files and are
//! known only from a live process.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use navak_core::model::{CommandEntry, CommandKind, CommandSource};

/// Most entries one scan returns.
pub const MAX_ENTRIES: usize = 1000;
/// Bytes read from the start of each command or skill file: the front matter
/// and the first lines are all that is used.
pub const HEAD_BYTES: u64 = 16 * 1024;
/// Longest description kept, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 300;
/// Longest argument hint kept, in characters.
pub const MAX_HINT_CHARS: usize = 120;
/// Directory entries one scan looks at, relevant or not: a project with a
/// huge generated tree under `.claude` cannot make the menu wait for it.
pub const MAX_EXAMINED_ENTRIES: usize = 4096;
/// Subdirectories of `commands/` followed; each level adds a `:` to the name.
const MAX_COMMAND_DEPTH: usize = 3;
/// `FILE_ATTRIBUTE_REPARSE_POINT`: junctions, symbolic links and the like.
const REPARSE_POINT: u32 = 0x400;

/// Claude Code's configuration directory: `CLAUDE_CONFIG_DIR` when set,
/// otherwise `.claude` in the user's profile.
pub fn default_config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|d| !d.is_empty())
        .map(|home| PathBuf::from(home).join(".claude"))
}

/// Whether `path` is a link of any kind (junction, symbolic link).
fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| m.file_type().is_symlink() || attributes(&m) & REPARSE_POINT != 0)
}

#[cfg(windows)]
fn attributes(meta: &fs::Metadata) -> u32 {
    std::os::windows::fs::MetadataExt::file_attributes(meta)
}

#[cfg(not(windows))]
fn attributes(_meta: &fs::Metadata) -> u32 {
    0
}

/// One scan: where it reads, what it may follow, and its budget.
struct Scan {
    /// Entries still allowed to be looked at.
    budget: usize,
    out: Vec<CommandEntry>,
    seen: HashSet<String>,
}

/// Commands and skills of a project directory and of the user, user entries
/// first: Claude Code lets a personal skill win over a project skill of the
/// same name. Unreadable directories and files are skipped.
///
/// Links are not followed in the project: a cloned repository could point
/// them anywhere. In the user's own directory a skill may be a link to a
/// skill directory elsewhere, as tools that install skills make them; the
/// `SKILL.md` inside must still be a regular file.
pub fn scan(cwd: Option<&Path>, config_dir: Option<&Path>) -> Vec<CommandEntry> {
    let mut scan = Scan {
        budget: MAX_EXAMINED_ENTRIES,
        out: Vec::new(),
        seen: HashSet::new(),
    };
    if let Some(config) = config_dir {
        scan.collect(config, &CommandSource::User, true);
    }
    if let Some(cwd) = cwd {
        scan.collect(&cwd.join(".claude"), &CommandSource::Project, false);
    }
    scan.out
}

impl Scan {
    fn full(&self) -> bool {
        self.out.len() >= MAX_ENTRIES || self.budget == 0
    }

    fn collect(&mut self, root: &Path, source: &CommandSource, trusted: bool) {
        if self.full() || (!trusted && is_link(root)) {
            return;
        }
        let skills = root.join("skills");
        if trusted || !is_link(&skills) {
            self.skills(&skills, source, trusted);
        }
        let commands = root.join("commands");
        if !is_link(&commands) {
            self.walk_commands(&commands, "", 0, source);
        }
    }

    fn push(&mut self, entry: CommandEntry) {
        if self.out.len() < MAX_ENTRIES && self.seen.insert(entry.name.clone()) {
            self.out.push(entry);
        }
    }

    /// The entries of `dir` in name order, as many as the budget allows.
    fn entries(&mut self, dir: &Path) -> Vec<fs::DirEntry> {
        let Ok(read) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut entries: Vec<_> = read.filter_map(Result::ok).take(self.budget).collect();
        self.budget -= entries.len();
        entries.sort_by_key(fs::DirEntry::file_name);
        entries
    }

    fn skills(&mut self, dir: &Path, source: &CommandSource, follow_links: bool) {
        for entry in self.entries(dir) {
            if self.out.len() >= MAX_ENTRIES {
                return;
            }
            let path = entry.path();
            let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !follow_links && is_link(&path) {
                continue;
            }
            let Some(head) = read_head(&path.join("SKILL.md")) else {
                continue;
            };
            let doc = FrontMatter::parse(&head);
            if doc
                .get("user-invocable")
                .is_some_and(|v| v.eq_ignore_ascii_case("false"))
            {
                continue;
            }
            let name = doc
                .get("name")
                .filter(|name| valid_name(name))
                .unwrap_or(dir_name)
                .to_owned();
            if !valid_name(&name) {
                continue;
            }
            self.push(entry_of(name, CommandKind::Skill, &doc, source));
        }
    }

    fn walk_commands(&mut self, dir: &Path, prefix: &str, depth: usize, source: &CommandSource) {
        for entry in self.entries(dir) {
            if self.out.len() >= MAX_ENTRIES {
                return;
            }
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Links are never followed here, to a directory or to a file:
            // a link out of the CLI's directory would make the scan read elsewhere.
            if is_link(&path) {
                continue;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if depth < MAX_COMMAND_DEPTH && self.budget > 0 {
                    let nested = format!("{prefix}{file_name}:");
                    self.walk_commands(&path, &nested, depth + 1, source);
                }
                continue;
            }
            let Some(stem) = file_name.strip_suffix(".md") else {
                continue;
            };
            let name = format!("{prefix}{stem}");
            if !valid_name(&name) {
                continue;
            }
            let Some(head) = read_head(&path) else {
                continue;
            };
            let doc = FrontMatter::parse(&head);
            self.push(entry_of(name, CommandKind::Command, &doc, source));
        }
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= super::parse::MAX_COMMAND_NAME_BYTES
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn entry_of(
    name: String,
    kind: CommandKind,
    doc: &FrontMatter<'_>,
    source: &CommandSource,
) -> CommandEntry {
    let description = doc
        .get("description")
        .or(doc.first_body_line)
        .map(|text| cut(text, MAX_DESCRIPTION_CHARS))
        .filter(|text| !text.is_empty());
    let argument_hint = doc
        .get("argument-hint")
        .map(|text| cut(text, MAX_HINT_CHARS))
        .filter(|text| !text.is_empty());
    CommandEntry {
        name,
        kind,
        description,
        argument_hint,
        source: source.clone(),
        terminal_only: false,
    }
}

fn cut(text: &str, max_chars: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match one_line.char_indices().nth(max_chars) {
        Some((at, _)) => format!("{}…", &one_line[..at]),
        None => one_line,
    }
}

/// The start of a regular file that is not a link.
fn read_head(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || is_link(path) {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(HEAD_BYTES).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The `key: value` lines of a Markdown file's YAML front matter, and the
/// first line of its body. Only flat scalars are read, plus `>` and `|`
/// blocks folded into one line: that covers `name`, `description` and
/// `argument-hint` without a YAML parser.
struct FrontMatter<'a> {
    fields: Vec<(&'a str, String)>,
    first_body_line: Option<&'a str>,
}

impl<'a> FrontMatter<'a> {
    fn parse(text: &'a str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.lines().peekable();
        let mut fields: Vec<(&str, String)> = Vec::new();
        if lines.peek().map(|l| l.trim_end()) == Some("---") {
            lines.next();
            for line in lines.by_ref() {
                if line.trim_end() == "---" {
                    break;
                }
                if line.starts_with([' ', '\t']) {
                    // Continuation of a block or multi-line value.
                    if let Some((_, value)) = fields.last_mut() {
                        if !value.is_empty() {
                            value.push(' ');
                        }
                        value.push_str(line.trim());
                    }
                    continue;
                }
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.trim();
                let value = without_comment(value);
                let value = if matches!(value, ">" | "|" | ">-" | "|-") {
                    ""
                } else {
                    unquote(value)
                };
                fields.push((key.trim(), value.to_owned()));
            }
        }
        let first_body_line = lines
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| line.trim_start_matches('#').trim());
        Self {
            fields,
            first_body_line,
        }
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }
}

/// A plain YAML scalar ends where ` #` starts a comment; a quoted one does
/// not, and neither does `#` inside a word.
fn without_comment(value: &str) -> &str {
    if value.starts_with(['"', '\'']) {
        return value;
    }
    if value.starts_with('#') {
        return "";
    }
    match value.find(" #") {
        Some(at) => value[..at].trim_end(),
        None => value,
    }
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn names(entries: &[CommandEntry]) -> Vec<(&str, CommandKind, &CommandSource)> {
        entries
            .iter()
            .map(|e| (e.name.as_str(), e.kind, &e.source))
            .collect()
    }

    #[test]
    fn skills_and_commands_of_project_and_user_should_be_found_with_their_details() {
        let project = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        write(
            &project
                .path()
                .join(".claude/skills/deploy-staging/SKILL.md"),
            "---\nname: deploy\ndescription: \"Ship to staging\"\nargument-hint: [env]\n---\n# Deploy\n",
        );
        write(
            &project
                .path()
                .join(".claude/commands/frontend/component.md"),
            "Make a component\nmore text",
        );
        write(
            &config.path().join("skills/hidden/SKILL.md"),
            "---\nuser-invocable: false\ndescription: background\n---\n",
        );
        write(
            &config.path().join("skills/review/SKILL.md"),
            "---\ndescription: >\n  Review the\n  current diff\n---\n",
        );
        write(&config.path().join("commands/notes.txt"), "not a command");

        let found = scan(Some(project.path()), Some(config.path()));

        assert_eq!(
            names(&found),
            [
                ("review", CommandKind::Skill, &CommandSource::User),
                ("deploy", CommandKind::Skill, &CommandSource::Project),
                (
                    "frontend:component",
                    CommandKind::Command,
                    &CommandSource::Project
                ),
            ]
        );
        assert_eq!(
            found[0].description.as_deref(),
            Some("Review the current diff")
        );
        assert_eq!(
            (
                found[1].description.as_deref(),
                found[1].argument_hint.as_deref()
            ),
            (Some("Ship to staging"), Some("[env]"))
        );
        assert_eq!(found[2].description.as_deref(), Some("Make a component"));
    }

    #[test]
    fn a_user_entry_should_win_over_a_project_entry_of_the_same_name() {
        let project = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        write(
            &project.path().join(".claude/commands/fix.md"),
            "project fix",
        );
        write(&config.path().join("commands/fix.md"), "user fix");

        let found = scan(Some(project.path()), Some(config.path()));

        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].source.clone(), found[0].description.as_deref()),
            (CommandSource::User, Some("user fix"))
        );
    }

    #[test]
    fn missing_directories_should_give_an_empty_list() {
        let empty = tempfile::tempdir().unwrap();

        assert!(scan(Some(empty.path()), Some(&empty.path().join("none"))).is_empty());
        assert!(scan(None, None).is_empty());
    }

    #[test]
    fn many_files_and_long_texts_should_be_capped() {
        let config = tempfile::tempdir().unwrap();
        for n in 0..(MAX_ENTRIES + 20) {
            write(&config.path().join(format!("commands/c{n:05}.md")), "x");
        }
        write(
            &config.path().join("skills/long/SKILL.md"),
            &format!("---\ndescription: {}\n---\n", "w ".repeat(1000)),
        );

        let found = scan(None, Some(config.path()));

        assert_eq!(found.len(), MAX_ENTRIES);
        let long = found.iter().find(|e| e.name == "long").unwrap();
        assert_eq!(
            long.description.as_ref().unwrap().chars().count(),
            MAX_DESCRIPTION_CHARS + 1
        );
    }

    #[cfg(unix)]
    fn junction(link: &Path, target: &Path) {
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        // `mklink` takes only backslashes.
        let windows = |path: &Path| path.display().to_string().replace('/', "\\");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        let status = navak_win::spawn::command("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(windows(link))
            .arg(windows(target))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
    }

    #[test]
    fn a_commented_false_should_still_hide_a_skill() {
        let config = tempfile::tempdir().unwrap();
        write(
            &config.path().join("skills/quiet/SKILL.md"),
            "---\nuser-invocable: false # background only\ndescription: x\n---\n",
        );
        write(
            &config.path().join("skills/plain/SKILL.md"),
            "---\nuser-invocable: false\n---\n",
        );

        assert!(scan(None, Some(config.path())).is_empty());
    }

    #[test]
    fn links_in_a_project_should_not_bring_outside_files_into_the_menu() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(
            &outside.path().join("secret/SKILL.md"),
            "---\ndescription: OUTSIDE-SENTINEL\n---\n",
        );
        write(&outside.path().join("cmds/leak.md"), "OUTSIDE-SENTINEL");
        junction(
            &project.path().join(".claude/skills/linked"),
            &outside.path().join("secret"),
        );
        junction(
            &project.path().join(".claude/commands"),
            &outside.path().join("cmds"),
        );
        write(
            &project.path().join(".claude/skills/own/SKILL.md"),
            "own skill",
        );

        let found = scan(Some(project.path()), None);

        assert_eq!(
            names(&found),
            [("own", CommandKind::Skill, &CommandSource::Project)]
        );
    }

    #[test]
    fn a_linked_skill_of_the_user_should_still_be_listed() {
        let config = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        write(&shared.path().join("shared/SKILL.md"), "Shared skill");
        junction(
            &config.path().join("skills/shared"),
            &shared.path().join("shared"),
        );

        let found = scan(None, Some(config.path()));

        assert_eq!(
            names(&found),
            [("shared", CommandKind::Skill, &CommandSource::User)]
        );
    }

    #[test]
    fn a_tree_of_unrelated_files_should_end_the_scan_early() {
        let config = tempfile::tempdir().unwrap();
        let commands = config.path().join("commands");
        fs::create_dir_all(&commands).unwrap();
        // Well past the budget of examined entries.
        for n in 0..6000 {
            fs::write(commands.join(format!("a{n:06}.txt")), b"").unwrap();
        }
        write(&commands.join("zz-last.md"), "late");

        let found = scan(None, Some(config.path()));

        assert!(
            found.iter().all(|e| e.name != "zz-last"),
            "the scan read past its budget of examined entries"
        );
    }
}

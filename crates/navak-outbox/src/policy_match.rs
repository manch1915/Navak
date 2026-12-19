//! Argument patterns of tool rules: command words, paths and argument fields.
//!
//! Every check runs in one of two modes. A rule that allows matches only what is certain: a
//! word known before the command runs, a path that normalizes without doubt, a field that is
//! present. A rule that asks or denies also matches what might be: a word only known at run
//! time, a subcommand behind an option of unknown arity, a path that cannot be read. A
//! mistake in that direction makes the decision stricter, never looser.

use serde_json::{Map, Value};

use crate::classify::normalize as normalize_program;
use crate::mcp_rules::{glob, normalize as normalize_name};
use crate::{Arg, CommandWords};

/// Longest pattern text, in bytes.
pub(crate) const MAX_PATTERN_LEN: usize = 1024;
/// Longest path that is matched, in characters; a longer one cannot be read.
const MAX_PATH_CHARS: usize = 4096;

/// A pattern on the words of one simple command, after wrappers were opened.
///
/// Written as text: `git push`, `cargo test *`, `rm -rf`. The first word is the program,
/// compared after the same normalization as the classifier (no folder, no `.exe`, any case).
/// Words that start with `-` are options that must be present anywhere among the arguments
/// (`--force` also as `--force=x`, `-rf` also as `-r -f` or `-fr`). The other words are the
/// leading positional words (the subcommand) in order; options and their values in between
/// do not count, so `git push` matches `git -C . push`. `*` stands for any one word.
/// The pattern matches by prefix: `git push` matches `git push origin main`. With `exact`,
/// the command has exactly as many positional words as the pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPattern {
    /// The program, normalized.
    pub program: String,
    /// Leading positional words; `*` is any one word.
    pub words: Vec<String>,
    /// Options that must be present.
    pub options: Vec<String>,
    /// No positional words beyond `words`.
    pub exact: bool,
}

impl CommandPattern {
    /// Reads a pattern from its text.
    pub fn parse(text: &str, exact: bool) -> Result<Self, &'static str> {
        if text.len() > MAX_PATTERN_LEN {
            return Err("the command pattern is too long");
        }
        let mut split = text.split_whitespace();
        let Some(program) = split.next() else {
            return Err("the command pattern is empty");
        };
        if program.contains(['*', '?']) || program.starts_with('-') {
            return Err("the first word of a command pattern names one program");
        }
        let program = normalize_program(program);
        if program.is_empty() {
            return Err("the first word of a command pattern names one program");
        }
        let mut words = Vec::new();
        let mut options = Vec::new();
        for word in split {
            if word.len() > 1 && word.starts_with('-') {
                if word.contains('*') {
                    return Err("an option in a command pattern has no `*`");
                }
                options.push(word.to_owned());
            } else if word == "*" || !word.contains('*') {
                words.push(word.to_owned());
            } else {
                return Err("`*` in a command pattern stands for a whole word");
            }
        }
        if !exact && words.last().is_some_and(|w| w == "*") {
            // `git push *` means the same as `git push`: the pattern is a prefix already.
            words.pop();
        }
        Ok(Self {
            program,
            words,
            options,
            exact,
        })
    }

    /// The pattern as text, as [`CommandPattern::parse`] reads it.
    pub fn to_text(&self) -> String {
        let mut out = vec![self.program.clone()];
        out.extend(self.words.iter().cloned());
        out.extend(self.options.iter().cloned());
        out.join(" ")
    }

    /// Whether the command matches. `strict`: only what is certain (for `allow`).
    pub(crate) fn matches(&self, command: &CommandWords, strict: bool) -> bool {
        if command.program != self.program {
            return false;
        }
        if !self
            .options
            .iter()
            .all(|o| has_option(&command.args, o, strict))
        {
            return false;
        }
        let positional = |i: usize| {
            command
                .positionals
                .get(i)
                .and_then(|&a| command.args.get(a))
        };
        let fits = |pattern: &str, arg: &Arg| {
            pattern == "*"
                || if strict {
                    !arg.dynamic && arg.text == pattern
                } else {
                    arg.dynamic || arg.text.eq_ignore_ascii_case(pattern)
                }
        };
        if strict {
            let needed = if self.exact {
                command.positionals.len()
            } else {
                self.words.len()
            };
            if command.certain < needed || (self.exact && needed != self.words.len()) {
                return false;
            }
            return self
                .words
                .iter()
                .enumerate()
                .all(|(i, w)| positional(i).is_some_and(|a| fits(w, a)));
        }
        let in_place = self
            .words
            .iter()
            .enumerate()
            .all(|(i, w)| positional(i).is_some_and(|a| fits(w, a)));
        let length_ok = !self.exact || command.positionals.len() == self.words.len();
        if in_place && length_ok {
            return true;
        }
        if command.certain >= command.positionals.len() && !command.args.iter().any(|a| a.dynamic) {
            return false;
        }
        // Where the subcommand starts is not certain: the words may stand anywhere in order.
        let mut rest = command.args.iter();
        self.words.iter().all(|w| rest.by_ref().any(|a| fits(w, a)))
    }
}

/// Whether an option is present among the arguments.
fn has_option(args: &[Arg], option: &str, strict: bool) -> bool {
    let same = |a: &str, b: &str| {
        if strict {
            a == b
        } else {
            a.eq_ignore_ascii_case(b)
        }
    };
    let mut done = false;
    for arg in args {
        if arg.text == "--" {
            done = true;
            continue;
        }
        if done {
            continue;
        }
        if arg.dynamic {
            if !strict && matches!(arg.text.chars().next(), Some('…' | '-')) {
                return true;
            }
            continue;
        }
        let text = arg.text.as_str();
        if same(text, option) {
            return true;
        }
        if let Some((name, _)) = text.split_once('=')
            && same(name, option)
        {
            return true;
        }
    }
    // `-rf` is also `-r -f`, `-fr` or `-vrf`.
    let short = option
        .strip_prefix('-')
        .filter(|s| !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric()));
    let Some(letters) = short else {
        return false;
    };
    let clusters: Vec<&str> = args
        .iter()
        .take_while(|a| a.text != "--")
        .filter(|a| !a.dynamic)
        .filter_map(|a| a.text.strip_prefix('-'))
        .filter(|s| !s.starts_with('-') && !s.is_empty())
        .map(|s| s.split('=').next().unwrap_or(s))
        .collect();
    letters.chars().all(|c| {
        clusters.iter().any(|s| {
            s.chars().any(|x| {
                if strict {
                    x == c
                } else {
                    x.eq_ignore_ascii_case(&c)
                }
            })
        })
    })
}

/// A pattern on a tool's arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgPattern {
    /// Words of a shell command.
    Command(CommandPattern),
    /// A glob on a path: relative to the project folder (`src/**`) or absolute
    /// (`C:/Users/**`). `*` and `?` stay inside one folder, `**` crosses folders. Compared
    /// after normalization: any case, `\` as `/`, `.` and `..` resolved, `\\?\` removed.
    Path(String),
    /// Globs on argument values by field name (`chat_id = "42"`, `url = "https://docs.rs/*"`).
    /// `*` matches any run of characters. Every listed field must match.
    Fields(Vec<(String, String)>),
}

/// A path pattern in its compared form.
pub(crate) fn normalize_path_pattern(pattern: &str) -> Result<String, &'static str> {
    if pattern.len() > MAX_PATTERN_LEN || pattern.trim().is_empty() {
        return Err("the path pattern is empty or too long");
    }
    let unified = pattern.replace('\\', "/").to_lowercase();
    // Repeated separators mean one, except the `//` that starts a UNC path.
    let (lead, body) = match unified.strip_prefix("//") {
        Some(body) => ("//", body),
        None => ("", unified.as_str()),
    };
    let mut text = lead.to_owned();
    for c in body.chars() {
        if !(c == '/' && text.ends_with('/') && text.len() > lead.len()) {
            text.push(c);
        }
    }
    while let Some(rest) = text.strip_prefix("./") {
        text = rest.to_owned();
    }
    if text.split('/').any(|c| c == "..") {
        return Err("a path pattern has no `..`");
    }
    if text.starts_with("//?/") || text.starts_with("//./") {
        return Err("a path pattern is written without `\\\\?\\`");
    }
    Ok(text)
}

/// Whether a path pattern is absolute.
pub(crate) fn is_absolute_pattern(pattern: &str) -> bool {
    pattern.starts_with('/') || has_drive(pattern) || pattern.starts_with('~')
}

fn has_drive(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// A path after normalization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NormPath {
    /// Resolved: the absolute form, and the form relative to the project when inside it.
    Known {
        absolute: Option<String>,
        relative: Option<String>,
    },
    /// A relative path with no project folder to read it against: where it points depends
    /// on the agent's current folder.
    Floating(String),
    /// Cannot be read with certainty: a device path, a drive-relative path, a NUL.
    Unreadable,
}

/// Normalizes a path the way Windows resolves it, relative to the project folder.
pub(crate) fn normalize_path(path: &str, project: Option<&str>) -> NormPath {
    let Some((root, comps)) = split_path(path) else {
        return NormPath::Unreadable;
    };
    match root {
        Some(root) => {
            let absolute = join(&root, &comps);
            let relative = project
                .and_then(|p| match split_path(p) {
                    Some((Some(proot), pcomps)) => Some(join(&proot, &pcomps)),
                    _ => None,
                })
                .and_then(|p| relative_to(&absolute, &p));
            NormPath::Known {
                absolute: Some(absolute),
                relative,
            }
        }
        None => match project.map(split_path) {
            Some(Some((Some(proot), pcomps))) => {
                let mut all = pcomps.clone();
                let base = pcomps.len();
                let mut escaped = false;
                for c in comps {
                    // `..` is already resolved inside `comps` unless it climbed above it.
                    if c == ".." {
                        if all.len() > base {
                            all.pop();
                        } else {
                            escaped = true;
                            all.pop();
                        }
                    } else {
                        all.push(c);
                    }
                }
                let absolute = join(&proot, &all);
                let relative = if escaped {
                    None
                } else {
                    Some(all[base..].join("/"))
                };
                NormPath::Known {
                    absolute: Some(absolute),
                    relative,
                }
            }
            Some(_) => NormPath::Unreadable,
            None => {
                if comps.iter().any(|c| c == "..") {
                    return NormPath::Unreadable;
                }
                NormPath::Floating(comps.join("/"))
            }
        },
    }
}

fn join(root: &str, comps: &[String]) -> String {
    let mut out = root.to_owned();
    out.push_str(&comps.join("/"));
    out
}

fn relative_to(absolute: &str, project: &str) -> Option<String> {
    let base = project.trim_end_matches('/');
    if absolute == base {
        return Some(String::new());
    }
    absolute
        .strip_prefix(base)
        .and_then(|r| r.strip_prefix('/'))
        .map(str::to_owned)
}

/// Splits a path into its root (`c:/`, `//server/share/`, `/`, `~/`) and resolved
/// components. A relative path keeps the `..` that climb above its start.
fn split_path(path: &str) -> Option<(Option<String>, Vec<String>)> {
    if path.is_empty() || path.contains('\0') || path.chars().count() > MAX_PATH_CHARS {
        return None;
    }
    let mut text = path.replace('\\', "/").to_lowercase();
    if let Some(rest) = text.strip_prefix("//?/unc/") {
        text = format!("//{rest}");
    } else if let Some(rest) = text.strip_prefix("//?/") {
        text = rest.to_owned();
    } else if text.starts_with("//./") || text.starts_with("//??/") {
        return None;
    }
    let (root, rest) = if let Some(rest) = text.strip_prefix("//") {
        let mut it = rest.splitn(3, '/');
        let server = it.next().unwrap_or("");
        let share = it.next().unwrap_or("");
        if server.is_empty() || share.is_empty() {
            return None;
        }
        (
            Some(format!("//{server}/{share}/")),
            it.next().unwrap_or("").to_owned(),
        )
    } else if has_drive(&text) {
        if text.as_bytes().get(2) != Some(&b'/') {
            // `c:foo` is relative to the current folder of drive C.
            return None;
        }
        (Some(text[..3].to_owned()), text[3..].to_owned())
    } else if let Some(rest) = text.strip_prefix('/') {
        (Some("/".to_owned()), rest.to_owned())
    } else if let Some(rest) = text.strip_prefix("~/") {
        (Some("~/".to_owned()), rest.to_owned())
    } else if text == "~" {
        (Some("~/".to_owned()), String::new())
    } else {
        (None, text)
    };
    let mut comps: Vec<String> = Vec::new();
    for raw in rest.split('/') {
        // Windows drops trailing dots and spaces and reads `name:stream` as `name`.
        let raw = raw.split(':').next().unwrap_or(raw);
        if raw == "." || raw.is_empty() {
            continue;
        }
        if raw == ".." {
            match comps.last() {
                Some(last) if last != ".." => {
                    comps.pop();
                }
                _ if root.is_some() => {}
                _ => comps.push("..".to_owned()),
            }
            continue;
        }
        let trimmed = raw.trim_end_matches(['.', ' ']);
        if trimmed.is_empty() {
            // `...` and `. .`: how Windows reads these is not certain.
            return None;
        }
        comps.push(trimmed.to_owned());
    }
    Some((root, comps))
}

impl NormPath {
    /// Whether a normalized pattern matches. `strict`: only what is certain.
    pub(crate) fn matches(&self, pattern: &str, strict: bool) -> bool {
        match self {
            Self::Unreadable => !strict,
            Self::Floating(relative) => {
                !strict && (is_absolute_pattern(pattern) || path_glob(pattern, relative))
            }
            Self::Known { absolute, relative } => {
                let target = if is_absolute_pattern(pattern) {
                    absolute.as_deref()
                } else {
                    relative.as_deref()
                };
                target.is_some_and(|t| path_glob(pattern, t))
            }
        }
    }

    /// The form a remembered rule names: relative inside the project, absolute outside.
    pub(crate) fn exact_form(&self) -> Option<String> {
        match self {
            Self::Known {
                relative: Some(r), ..
            } if !r.is_empty() => Some(r.clone()),
            Self::Known {
                absolute: Some(a), ..
            } => Some(a.clone()),
            _ => None,
        }
    }
}

/// Glob on a normalized path: `*` and `?` inside one folder, `**` across folders, `**/` also
/// matches no folder.
pub(crate) fn path_glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    // memo[i][j]: pattern from i matches text from j.
    let mut memo = vec![None::<bool>; (p.len() + 1) * (t.len() + 1)];
    glob_at(&p, &t, 0, 0, &mut memo)
}

fn glob_at(p: &[char], t: &[char], i: usize, j: usize, memo: &mut [Option<bool>]) -> bool {
    let key = i * (t.len() + 1) + j;
    if let Some(known) = memo.get(key).copied().flatten() {
        return known;
    }
    let result = match p.get(i) {
        None => j == t.len(),
        Some('*') if p.get(i + 1) == Some(&'*') => {
            let next = i + 2;
            // `**/` may match nothing at all.
            let skip_slash = p.get(next) == Some(&'/') && glob_at(p, t, next + 1, j, memo);
            skip_slash || (j..=t.len()).any(|k| glob_at(p, t, next, k, memo))
        }
        Some('*') => {
            let mut k = j;
            loop {
                if glob_at(p, t, i + 1, k, memo) {
                    break true;
                }
                if k >= t.len() || t[k] == '/' {
                    break false;
                }
                k += 1;
            }
        }
        Some('?') => t.get(j).is_some_and(|&c| c != '/') && glob_at(p, t, i + 1, j + 1, memo),
        Some(&c) => t.get(j) == Some(&c) && glob_at(p, t, i + 1, j + 1, memo),
    };
    if let Some(slot) = memo.get_mut(key) {
        *slot = Some(result);
    }
    result
}

/// Whether argument fields match. `strict`: every value of a list must match and a field
/// that is missing or not text fails; otherwise any value of a list is enough and case is
/// ignored.
pub(crate) fn fields_match(
    fields: &[(String, String)],
    arguments: Option<&Map<String, Value>>,
    strict: bool,
) -> bool {
    fields.iter().all(|(name, pattern)| {
        let Some(arguments) = arguments else {
            return false;
        };
        let wanted = normalize_name(name);
        let values: Vec<&Value> = arguments
            .iter()
            .filter(|(k, _)| normalize_name(k) == wanted)
            .map(|(_, v)| v)
            .collect();
        if values.is_empty() {
            return false;
        }
        let one = |v: &Value| match scalar(v) {
            Some(text) if strict => glob(pattern, &text),
            Some(text) => glob(&pattern.to_lowercase(), &text.to_lowercase()),
            None => false,
        };
        let check = |v: &Value| match v {
            Value::Array(items) if strict => !items.is_empty() && items.iter().all(one),
            Value::Array(items) => items.iter().any(one),
            other => one(other),
        };
        if strict {
            values.into_iter().all(check)
        } else {
            values.into_iter().any(check)
        }
    })
}

pub(crate) fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(abs: Option<&str>, rel: Option<&str>) -> NormPath {
        NormPath::Known {
            absolute: abs.map(str::to_owned),
            relative: rel.map(str::to_owned),
        }
    }

    #[test]
    fn paths_normalize_like_windows() {
        let p = Some(r"C:\Projects\App");
        assert_eq!(
            normalize_path(r"src\Main.rs", p),
            known(Some("c:/projects/app/src/main.rs"), Some("src/main.rs"))
        );
        assert_eq!(
            normalize_path(r"src\..\..\other\x", p),
            known(Some("c:/projects/other/x"), None)
        );
        assert_eq!(
            normalize_path(r"\\?\C:\Projects\App\.env", p),
            known(Some("c:/projects/app/.env"), Some(".env"))
        );
        assert_eq!(
            normalize_path(r"\\?\UNC\srv\share\x", p),
            known(Some("//srv/share/x"), None)
        );
        assert_eq!(
            normalize_path("secret.txt. ", p),
            known(Some("c:/projects/app/secret.txt"), Some("secret.txt"))
        );
        assert_eq!(
            normalize_path("a.txt::$DATA", p),
            known(Some("c:/projects/app/a.txt"), Some("a.txt"))
        );
        assert_eq!(normalize_path(r"\\.\pipe\x", p), NormPath::Unreadable);
        assert_eq!(normalize_path("c:foo", p), NormPath::Unreadable);
        assert_eq!(normalize_path("a/.../b", p), NormPath::Unreadable);
    }

    #[test]
    fn globs_respect_folders() {
        assert!(path_glob("src/**", "src/a/b.rs"));
        assert!(path_glob("**/.env", ".env"));
        assert!(path_glob("**/.env", "a/b/.env"));
        assert!(path_glob("src/*.rs", "src/a.rs"));
        assert!(!path_glob("src/*.rs", "src/a/b.rs"));
        assert!(path_glob("?.md", "a.md"));
        assert!(!path_glob("?.md", "ab.md"));
    }
}

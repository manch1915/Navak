//! Statements that change the environment of the statements after them.
//!
//! A variable set before a program on the same line (`X=1 git diff`) is read with that
//! program. A statement of its own (`export X=1`, `$env:X = 1`, `set X=1`) changes every
//! later command of the line in the same way, so its names are carried to them.

use crate::Shell;
use crate::classify::{is_reserved, normalize};
use crate::lex::{MARK, RawCommand, Word};
use crate::wrappers::assignment;

/// Stands for a variable whose name is only known at run time.
pub(crate) const COMPUTED_NAME: &str = "…";

/// Most distinct names carried to a command. Every part keeps its own copy of the list, so
/// a long line of assignments would otherwise cost time and memory with the square of its
/// length; past the limit the list ends in [`COMPUTED_NAME`], the worst case.
pub(crate) const MAX_ENV_NAMES: usize = 16;

/// Longest name kept in the list, in bytes. A longer one could be most of the line, and
/// every part keeps its own copy of the list; it stands as [`COMPUTED_NAME`] instead.
pub(crate) const MAX_ENV_NAME_LEN: usize = 128;

/// Adds a name to the variables set for later commands: once, and as [`COMPUTED_NAME`]
/// once the list is full or when the name is too long to keep.
pub(crate) fn add_env(list: &mut Vec<String>, name: String) {
    let name = if name.len() > MAX_ENV_NAME_LEN {
        COMPUTED_NAME.to_owned()
    } else {
        name
    };
    if list.contains(&name) {
        return;
    }
    if list.len() < MAX_ENV_NAMES {
        list.push(name);
    } else if !list.iter().any(|n| n == COMPUTED_NAME) {
        list.push(COMPUTED_NAME.to_owned());
    }
}

/// What one statement does to the environment of the statements after it.
#[derive(Debug, Default)]
struct Change {
    names: Vec<String>,
    /// A variable whose name is only known at run time changes.
    computed: bool,
}

impl Change {
    fn name(&mut self, word: &Word, name: &str) {
        if word.dynamic || name.is_empty() || name.contains(MARK) {
            self.computed = true;
        } else {
            self.names.push(name.to_owned());
        }
    }
}

/// The environment variables a statement sets for the statements after it, and whether it
/// sets one whose name is only known at run time.
pub(crate) fn env_set_by(raw: &RawCommand, shell: Shell) -> (Vec<String>, bool) {
    let mut change = Change {
        names: raw.sets_env.clone(),
        computed: false,
    };
    match shell {
        Shell::Posix => posix(&raw.words, &mut change),
        Shell::PowerShell => powershell(&raw.words, &mut change),
        Shell::Cmd => cmd(&raw.words, &mut change),
    }
    (change.names, change.computed)
}

/// A shell variable name, as `bash` accepts it after `export` or `unset`.
fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `X=1` alone, `export`, `declare`, `typeset`, `local`, `readonly`, `unset`, `read` and
/// `printf -v`, also behind `builtin` or `command`. A plain shell variable reaches only
/// the shell, but one the shell already exports (`PATH`, `GIT_DIR`) reaches every program.
fn posix(words: &[Word], change: &mut Change) {
    let mut i = 0usize;
    let mut assigned = Vec::new();
    while let Some(w) = words.get(i) {
        if is_reserved(w, Shell::Posix) {
            i += 1;
        } else if let Some(name) = assignment(w) {
            assigned.push(name);
            i += 1;
        } else {
            break;
        }
    }
    while words
        .get(i)
        .is_some_and(|w| !w.dynamic && matches!(w.text.as_str(), "builtin" | "command"))
    {
        i += 1;
        while words
            .get(i)
            .is_some_and(|w| matches!(w.text.as_str(), "-p" | "--"))
        {
            i += 1;
        }
    }
    let Some(first) = words.get(i) else {
        // Only assignments: they stay for the rest of the line.
        change.names.extend(assigned);
        return;
    };
    if first.dynamic {
        // The program is not known; its part is unreadable on its own.
        return;
    }
    let args = &words[i + 1..];
    match first.text.as_str() {
        "export" | "declare" | "typeset" | "local" | "readonly" => {
            // Assignments before a declaration stay too in POSIX mode.
            change.names.extend(assigned);
            declared(args, change);
        }
        "unset" => {
            for w in args {
                if w.dynamic {
                    change.computed = true;
                } else if is_identifier(&w.text) {
                    change.names.push(w.text.clone());
                }
            }
        }
        "read" => read(args, change),
        "printf" => printf(args, change),
        _ => {}
    }
}

/// The names after `export` and the other declaration commands: `X=1`, `X`, `a[0]=1`.
fn declared(args: &[Word], change: &mut Change) {
    for w in args {
        if let Some(name) = assignment(w) {
            change.names.push(name);
            continue;
        }
        if w.dynamic {
            // `export "$n=1"`, or an option or a name built at run time.
            change.computed = true;
            continue;
        }
        if w.text.starts_with(['-', '+']) {
            continue;
        }
        let name = w.text.split(['=', '[']).next().unwrap_or_default();
        if is_identifier(name) {
            change.names.push(name.to_owned());
        }
    }
}

/// `read [-ers] [-a array] [-d delim] [-i text] [-n|-N count] [-p prompt] [-t timeout]
/// [-u fd] [name ...]`; without a name it sets `REPLY`.
fn read(args: &[Word], change: &mut Change) {
    const VALUES: &[char] = &['a', 'd', 'i', 'n', 'N', 'p', 't', 'u'];
    let mut named = false;
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        i += 1;
        if !w.dynamic && w.text.len() > 1 && w.text.starts_with('-') {
            for (at, letter) in w.text.char_indices().skip(1) {
                if !VALUES.contains(&letter) {
                    continue;
                }
                let attached = &w.text[at + letter.len_utf8()..];
                let value = if attached.is_empty() {
                    i += 1;
                    args.get(i - 1)
                } else {
                    None
                };
                if letter == 'a' {
                    named = true;
                    match value {
                        Some(v) => change.name(v, &v.text),
                        None if attached.is_empty() => change.computed = true,
                        None => change.name(w, attached),
                    }
                }
                break;
            }
            continue;
        }
        named = true;
        change.name(w, &w.text);
    }
    if !named {
        change.names.push("REPLY".to_owned());
    }
}

/// `printf -v NAME ...` stores the output in a variable.
fn printf(args: &[Word], change: &mut Change) {
    let Some(first) = args.first() else {
        return;
    };
    let name = if first.text == "-v" {
        match args.get(1) {
            Some(w) => (w, w.text.as_str()),
            None => return,
        }
    } else if let Some(attached) = first.text.strip_prefix("-v") {
        (first, attached)
    } else {
        return;
    };
    let plain = name.1.split('[').next().unwrap_or_default();
    change.name(name.0, plain);
}

/// Cmdlets that only read an item, so naming `env:X` changes nothing.
const PS_READERS: &[&str] = &[
    "get-item",
    "gi",
    "get-childitem",
    "gci",
    "ls",
    "dir",
    "get-content",
    "gc",
    "cat",
    "type",
    "test-path",
    "resolve-path",
    "rvpa",
    "split-path",
    "join-path",
    "get-itemproperty",
    "gp",
    "write-output",
    "echo",
    "write",
    "write-host",
    "select-string",
    "sls",
];

/// Cmdlets that write the item a path names: with a path only known at run time, the
/// item may be an environment variable.
const PS_WRITERS: &[&str] = &[
    "new-item",
    "ni",
    "set-item",
    "si",
    "set-content",
    "sc",
    "add-content",
    "ac",
    "clear-content",
    "clc",
    "clear-item",
    "cli",
    "remove-item",
    "ri",
    "rm",
    "del",
    "erase",
    "rd",
    "rmdir",
    "rename-item",
    "rni",
    "ren",
    "copy-item",
    "copy",
    "cp",
    "cpi",
    "move-item",
    "move",
    "mv",
    "mi",
];

/// Parameters of the item cmdlets whose value is not a path.
const PS_NOT_PATH: &[&str] = &[
    "value",
    "itemtype",
    "type",
    "encoding",
    "stream",
    "credential",
    "filter",
    "include",
    "exclude",
];

/// Switches of the item cmdlets: they take no value, so the word after one is a positional.
const PS_SWITCHES: &[&str] = &[
    "nonewline",
    "force",
    "recurse",
    "confirm",
    "whatif",
    "passthru",
];

/// `New-Item env:X`, `-Path:env:X`, `Remove-Item Env:\X`, `Environment::X` and any other
/// cmdlet that is given the environment drive; `Set-Location env:` makes every later
/// relative path one, so it counts as a name not known.
fn powershell(words: &[Word], change: &mut Change) {
    let Some(first) = words.first().filter(|w| !w.dynamic) else {
        return;
    };
    let program = normalize(&first.text);
    let args = &words[1..];
    if !PS_READERS.contains(&program.as_str()) {
        for w in args {
            if let Some(name) = env_drive_item(&w.text) {
                let plain = !name.contains(['*', '?', '[']);
                change.name(w, if plain { name } else { "" });
            }
        }
    }
    if PS_WRITERS.contains(&program.as_str()) && writes_computed_path(&program, args) {
        change.computed = true;
    }
}

/// The item a word names on the environment drive, possibly empty for the drive itself.
fn env_drive_item(text: &str) -> Option<&str> {
    let mut t = text.trim_start_matches(['"', '\'']);
    if t.starts_with('-') {
        // `-Path:env:X`: the value attached to a parameter.
        t = t.split_once(':')?.1;
    }
    fn strip<'a>(t: &'a str, prefix: &str) -> Option<&'a str> {
        t.get(..prefix.len())
            .filter(|p| p.eq_ignore_ascii_case(prefix))
            .map(|_| &t[prefix.len()..])
    }
    let unqualified = strip(t, "microsoft.powershell.core\\").unwrap_or(t);
    let rest = strip(unqualified, "environment::").or_else(|| strip(unqualified, "env:"))?;
    Some(rest.trim_start_matches(['\\', '/']))
}

/// Whether an item cmdlet is given a path only known at run time: its first positional
/// word (and the second, the destination, for copy, move and rename), or the value of a
/// parameter that may be a path. A switch before a word is not told from a parameter
/// that takes it, so such a word counts as a path.
fn writes_computed_path(program: &str, args: &[Word]) -> bool {
    let two_paths = matches!(
        program,
        "rename-item"
            | "rni"
            | "ren"
            | "copy-item"
            | "copy"
            | "cp"
            | "cpi"
            | "move-item"
            | "move"
            | "mv"
            | "mi"
    );
    let named = |list: &[&str], param: &str| {
        let param = param.to_lowercase();
        param.len() >= 2 && list.iter().any(|p| p.starts_with(&param))
    };
    let not_path = |param: &str| named(PS_NOT_PATH, param);
    let mut positional = 0usize;
    let mut after: Option<&str> = None;
    for w in args {
        if !w.dynamic && w.text.len() > 1 && w.text.starts_with('-') {
            let body = &w.text[1..];
            match body.split_once(':') {
                Some((param, value)) => {
                    if value.contains(MARK) && !not_path(param) {
                        return true;
                    }
                    after = None;
                }
                None => after = Some(body),
            }
            continue;
        }
        let path_like = match after.take() {
            // `-Force $p`: a switch takes no value, and a word that may follow one is read
            // as the path.
            Some(param) if named(PS_SWITCHES, param) => {
                positional += 1;
                true
            }
            Some(param) => !not_path(param),
            None => {
                positional += 1;
                positional == 1 || (two_paths && positional == 2)
            }
        };
        if w.dynamic && path_like {
            return true;
        }
    }
    false
}

/// `set NAME=value`, `set /p NAME=prompt` and every variable `set /a` assigns, also behind
/// `call`.
fn cmd(words: &[Word], change: &mut Change) {
    let mut i = 0usize;
    while words
        .get(i)
        .is_some_and(|w| !w.dynamic && normalize(&w.text) == "call")
    {
        i += 1;
    }
    let Some(first) = words.get(i).filter(|w| !w.dynamic) else {
        return;
    };
    if normalize(&first.text) != "set" {
        return;
    }
    let args = &words[i + 1..];
    if args.iter().any(|w| w.text.eq_ignore_ascii_case("/a")) {
        arithmetic(args, change);
        return;
    }
    let Some(w) = args.iter().find(|w| !w.text.starts_with('/')) else {
        return;
    };
    match w.text.split_once('=') {
        Some((name, _)) => change.name(&Word::literal(name), name),
        // `set %X%` may hold `NAME=value` once expanded.
        None if w.dynamic => change.computed = true,
        None => {}
    }
}

/// `set /a x=1, y+=2, z=(w=3)`: every name before an assignment operator.
fn arithmetic(args: &[Word], change: &mut Change) {
    let expression = args
        .iter()
        .filter(|w| !w.text.eq_ignore_ascii_case("/a"))
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    for piece in expression.split([',', '(', ')']) {
        let Some((left, _)) = piece.split_once('=') else {
            continue;
        };
        let name = left
            .trim_end_matches(['+', '-', '*', '/', '%', '&', '|', '^', '<', '>', ' '])
            .trim();
        let plain = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$' | '#' | '@'));
        if plain {
            change.names.push(name.to_owned());
        } else {
            change.computed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_drive_items() {
        assert_eq!(env_drive_item("env:X"), Some("X"));
        assert_eq!(env_drive_item(r"Env:\X"), Some("X"));
        assert_eq!(env_drive_item("-Path:env:X"), Some("X"));
        assert_eq!(
            env_drive_item(r"Microsoft.PowerShell.Core\Environment::X"),
            Some("X")
        );
        assert_eq!(env_drive_item("env:"), Some(""));
        assert_eq!(env_drive_item("C:\\x"), None);
        assert_eq!(env_drive_item("-Path"), None);
    }

    #[test]
    fn cmd_arithmetic_names() {
        let mut change = Change::default();
        arithmetic(&[Word::literal("x+=1,y=(z=2)")], &mut change);
        assert_eq!(change.names, vec!["x", "y", "z"]);
        assert!(!change.computed);
    }
}

//! Programs that start another program named in their own arguments, while still doing
//! their own work: `find -exec`, `fd -x`, `git grep -O`. The program they start is read as a
//! command of its own, so its class counts like any other part of the line.
//!
//! Programs that only start another one (`xargs`, `npx`, `npm exec`) are wrappers instead:
//! see `wrappers.rs`.

use crate::UnknownReason;
use crate::lex::{MARK, Word};
use crate::matcher::Scan;

/// A program started from the arguments of another.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Inner {
    /// The words of the program it runs, as it passes them (no shell in between).
    Argv(Vec<Word>),
    /// Text that a shell runs.
    Script(String),
    /// A program is started, but its name is not on the command line.
    Unknown(UnknownReason),
}

/// The programs that `program` starts from its arguments; empty for most programs.
pub(crate) fn inner_commands(program: &str, args: &[Word], scan: &Scan) -> Vec<Inner> {
    match program {
        "find" => find(args),
        "fd" | "fdfind" => fd(args),
        "git" => git_grep(args, scan),
        _ => Vec::new(),
    }
}

/// `{}` and its `fd` forms (`{/}`, `{.}`, ...) become the found file names: only known at
/// run time, and a program named `{}` runs the files themselves.
fn substituted(word: &Word) -> Word {
    if word.text.contains('{') && word.text.contains('}') {
        let mut text = word.text.clone();
        while let (Some(open), Some(close)) = (text.find('{'), text.find('}')) {
            if close < open {
                break;
            }
            text.replace_range(open..=close, &MARK.to_string());
        }
        Word {
            dynamic: true,
            text,
            quoted: word.quoted,
        }
    } else {
        word.clone()
    }
}

/// Words from `start` up to the `;` that ends an exec option (or `+` right after `{}` for
/// `find`), and the index after the terminator.
fn until_terminator(args: &[Word], start: usize, plus_ends: bool) -> (Vec<Word>, usize) {
    let mut words = Vec::new();
    let mut i = start;
    while let Some(w) = args.get(i) {
        i += 1;
        if !w.dynamic && w.text == ";" {
            break;
        }
        if plus_ends
            && !w.dynamic
            && w.text == "+"
            && words
                .last()
                .is_some_and(|p: &Word| p.text == MARK.to_string())
        {
            break;
        }
        words.push(substituted(w));
    }
    (words, i)
}

fn find(args: &[Word]) -> Vec<Inner> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        i += 1;
        if !w.dynamic && matches!(w.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            let (words, next) = until_terminator(args, i, true);
            if !words.is_empty() {
                out.push(Inner::Argv(words));
            }
            i = next;
        }
    }
    out
}

/// Short options of `fd` that take a value: a letter after one of them in a cluster is that
/// value, not an option.
const FD_VALUE_SHORT: &[char] = &['d', 't', 'e', 'E', 'S', 'c', 'j', 'o'];

fn fd(args: &[Word]) -> Vec<Inner> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        i += 1;
        let t = w.text.as_str();
        if w.dynamic || !t.starts_with('-') || t.len() < 2 {
            continue;
        }
        if t == "--" {
            break;
        }
        // The first word of the command, when it is written into the option word.
        let first: Option<&str> = if let Some(long) = t.strip_prefix("--") {
            match long.split_once('=') {
                Some(("exec" | "exec-batch", value)) => Some(value),
                None if long == "exec" || long == "exec-batch" => Some(""),
                _ => None,
            }
        } else {
            let mut found = None;
            for (at, c) in t.char_indices().skip(1) {
                if c == 'x' || c == 'X' {
                    found = Some(&t[at + 1..]);
                    break;
                }
                if FD_VALUE_SHORT.contains(&c) {
                    break;
                }
            }
            found
        };
        let Some(first) = first else {
            continue;
        };
        let (mut words, next) = until_terminator(args, i, false);
        if !first.is_empty() {
            words.insert(0, substituted(&Word::literal(first)));
        }
        if !words.is_empty() {
            out.push(Inner::Argv(words));
        }
        i = next;
    }
    out
}

/// Short options of `git grep` that take a value.
const GREP_VALUE_SHORT: &[char] = &['e', 'f', 'A', 'B', 'C', 'm'];

/// `git grep -O<pager>` / `--open-files-in-pager=<pager>` runs the pager through a shell
/// with the matching files; without a value the pager comes from the configuration.
fn git_grep(args: &[Word], scan: &Scan) -> Vec<Inner> {
    if scan.first_unknown_at == Some(0) {
        return Vec::new();
    }
    let Some(&at) = scan.positionals.first() else {
        return Vec::new();
    };
    if args
        .get(at)
        .is_none_or(|w| w.dynamic || !w.text.eq_ignore_ascii_case("grep"))
    {
        return Vec::new();
    }
    let pager = |value: Option<&str>| match value {
        Some(text) if !text.is_empty() => Inner::Script(text.to_owned()),
        _ => Inner::Unknown(UnknownReason::DynamicProgram),
    };
    let mut out = Vec::new();
    let mut i = at + 1;
    while let Some(w) = args.get(i) {
        i += 1;
        let t = w.text.as_str();
        if w.dynamic || !t.starts_with('-') || t.len() < 2 {
            continue;
        }
        if t == "--" {
            break;
        }
        if let Some(long) = t.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            // Git takes any unambiguous start of a long option; `--o` is also `--or`.
            if name.len() >= 2 && "open-files-in-pager".starts_with(name) {
                out.push(pager(value));
            }
            continue;
        }
        for (pos, c) in t.char_indices().skip(1) {
            if c == 'O' {
                out.push(pager(Some(&t[pos + 1..])));
                break;
            }
            if GREP_VALUE_SHORT.contains(&c) {
                if pos + 1 == t.len() {
                    i += 1;
                }
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<Word> {
        list.iter().map(|t| Word::literal(t)).collect()
    }

    fn argv(inner: &Inner) -> Vec<String> {
        match inner {
            Inner::Argv(words) => words.iter().map(|w| w.text.clone()).collect(),
            other => vec![format!("{other:?}")],
        }
    }

    #[test]
    fn find_gives_every_exec_command() {
        let got = find(&words(&[
            ".", "-exec", "ls", "{}", ";", "-name", "x", "-ok", "git", "push", "{}", "+",
        ]));
        assert_eq!(got.len(), 2);
        assert_eq!(argv(&got[0]), vec!["ls".to_owned(), MARK.to_string()]);
        assert_eq!(
            argv(&got[1]),
            vec!["git".to_owned(), "push".to_owned(), MARK.to_string()]
        );
        // A `+` that does not follow `{}` is an argument.
        let got = find(&words(&[".", "-exec", "echo", "+", "x", ";"]));
        assert_eq!(argv(&got[0]), vec!["echo", "+", "x"]);
        assert!(find(&words(&[".", "-name", "exec"])).is_empty());
    }

    #[test]
    fn fd_reads_clusters_and_long_forms() {
        assert_eq!(
            argv(&fd(&words(&["-Hxgit", "push"]))[0]),
            vec!["git", "push"]
        );
        assert_eq!(argv(&fd(&words(&["--exec=sh", "x"]))[0]), vec!["sh", "x"]);
        assert_eq!(
            argv(&fd(&words(&["-X", "rm", ";", "-e", "rs"]))[0]),
            vec!["rm"]
        );
        // `-ex` is the extension `x`.
        assert!(fd(&words(&["-ex", "src"])).is_empty());
        assert!(fd(&words(&["-H", "-t", "f", "x"])).is_empty());
    }

    #[test]
    fn git_grep_gives_the_pager() {
        let scan = |args: &[Word]| Scan {
            positionals: (0..args.len())
                .filter(|&i| !args[i].text.starts_with('-'))
                .collect(),
            ..Scan::default()
        };
        let a = words(&["grep", "-nOsh", "x"]);
        assert_eq!(git_grep(&a, &scan(&a)), vec![Inner::Script("sh".into())]);
        let a = words(&["grep", "--open=less", "x"]);
        assert_eq!(git_grep(&a, &scan(&a)), vec![Inner::Script("less".into())]);
        let a = words(&["grep", "-O", "x"]);
        assert_eq!(
            git_grep(&a, &scan(&a)),
            vec![Inner::Unknown(UnknownReason::DynamicProgram)]
        );
        // `-e O` is a pattern, and `--or` is not the pager option.
        let a = words(&["grep", "-eO", "--or", "-e", "-O"]);
        assert!(git_grep(&a, &scan(&a)).is_empty());
        let a = words(&["log", "-Osh"]);
        assert!(git_grep(&a, &scan(&a)).is_empty());
    }
}

//! Programs that run another command: shells, launchers and prefixes.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::lex::{MARK, Word};
use crate::{Shell, UnknownReason};

/// What a wrapper runs.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// The command is the arguments from `start` on.
    Argv {
        start: usize,
        /// Environment variables the wrapper sets.
        env: Vec<String>,
        /// The wrapper adds arguments read at run time (`xargs`).
        append_dynamic: bool,
    },
    /// The command is a script for another shell.
    Script {
        text: String,
        shell: Shell,
        /// A word of the outer shell that became part of `text` changes at run time.
        computed: bool,
    },
    /// The command cannot be read.
    Unknown(UnknownReason),
}

fn argv(start: usize) -> Step {
    Step::Argv {
        start,
        env: Vec::new(),
        append_dynamic: false,
    }
}

fn join(words: &[Word]) -> String {
    words
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the outer shell changes any of `words` at run time (a variable, a pattern of
/// file names). The script text stays as written: a mark added to it would join the last
/// word there and turn a readable command into a computed one.
fn computed(words: &[Word]) -> bool {
    words.iter().any(|w| w.dynamic)
}

/// A script for an inner shell made of `words`.
fn script(words: &[Word], shell: Shell) -> Step {
    Step::Script {
        text: join(words),
        shell,
        computed: computed(words),
    }
}

/// Opens a wrapper, or returns `None` when `name` is not one.
pub(crate) fn unwrap(name: &str, args: &[Word]) -> Option<Step> {
    let step = match name {
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "ash" | "mksh" => posix_shell(args),
        "cmd" => cmd(args),
        "powershell" => powershell(args, true),
        "pwsh" => powershell(args, false),
        "wsl" => wsl(args),
        "env" => env(args),
        "sudo" | "doas" => prefix(
            args,
            &[
                "-E",
                "-H",
                "-n",
                "-S",
                "-b",
                "-k",
                "-K",
                "-A",
                "-P",
                "-i",
                "-s",
                "--preserve-env",
                "--login",
                "--shell",
                "--non-interactive",
            ],
            &[
                "-u", "-g", "-h", "-p", "-C", "-D", "-T", "-r", "-t", "-U", "--user", "--group",
                "--host", "--prompt", "--chdir",
            ],
            0,
            true,
        ),
        "xargs" => match prefix(
            args,
            &[
                "-0",
                "-r",
                "-t",
                "-p",
                "-x",
                "-o",
                "-i",
                "--null",
                "--no-run-if-empty",
                "--verbose",
                "--interactive",
                "--open-tty",
                "--exit",
            ],
            &[
                "-n",
                "-L",
                "-P",
                "-s",
                "-d",
                "-E",
                "-I",
                "-a",
                "-l",
                "--max-args",
                "--max-lines",
                "--max-procs",
                "--max-chars",
                "--delimiter",
                "--arg-file",
                "--replace",
                "--eof",
            ],
            0,
            false,
        ) {
            Step::Argv { start, env, .. } if start < args.len() => Step::Argv {
                start,
                env,
                append_dynamic: true,
            },
            // `xargs` alone runs `echo` with the input.
            Step::Argv { .. } => Step::Unknown(UnknownReason::Indirect),
            other => other,
        },
        "nohup" | "builtin" | "call" | "busybox" => prefix(args, &[], &[], 0, false),
        "watch" => watch(args),
        "exec" => prefix(args, &["-c", "-l"], &["-a"], 0, false),
        "command" => prefix(args, &["-p", "-v", "-V"], &[], 0, false),
        "nice" => prefix(args, &[], &["-n", "--adjustment"], 0, false),
        "time" => prefix(
            args,
            &["-p", "-a", "-v", "--portability", "--append", "--verbose"],
            &["-f", "-o", "--format", "--output"],
            0,
            false,
        ),
        "timeout" => prefix(
            args,
            &["-v", "--foreground", "--preserve-status", "--verbose"],
            &["-s", "-k", "--signal", "--kill-after"],
            1,
            false,
        ),
        "stdbuf" => prefix(
            args,
            &[],
            &["-i", "-o", "-e", "--input", "--output", "--error"],
            0,
            false,
        ),
        "npx" | "pnpx" | "bunx" => npx(args),
        "npm" | "pnpm" | "yarn" | "bun" => return package_runner(name, args),
        "eval" | "source" | "." | "iex" | "invoke-expression" | "start-process" | "saps"
        | "start" | "start-job" | "invoke-command" | "icm" | "su" | "runas" => {
            Step::Unknown(UnknownReason::Indirect)
        }
        _ => return None,
    };
    Some(step)
}

/// Skips the options of a prefix command and `skip` positional words (the duration of
/// `timeout`); short value options may carry the value attached (`-n1`).
fn prefix(args: &[Word], flags: &[&str], values: &[&str], skip: usize, assignments: bool) -> Step {
    let mut env = Vec::new();
    let mut skipped = 0usize;
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        if w.dynamic && w.could_be_option() {
            return Step::Unknown(UnknownReason::WrapperOption);
        }
        let t = w.text.as_str();
        if t == "--" {
            i += 1;
            break;
        }
        if t.len() > 1 && t.starts_with('-') && !w.dynamic {
            let name = t.split('=').next().unwrap_or(t);
            if flags.contains(&name) {
                i += 1;
            } else if values.contains(&name) {
                i += if name.len() < t.len() { 1 } else { 2 };
            } else if values
                .iter()
                .any(|v| v.len() == 2 && t.starts_with(v) && !t.starts_with("--"))
            {
                i += 1;
            } else if t[1..].chars().all(|c| c.is_ascii_digit()) {
                // `nice -5`
                i += 1;
            } else {
                return Step::Unknown(UnknownReason::WrapperOption);
            }
            continue;
        }
        if assignments && let Some(name) = assignment(w) {
            env.push(name);
            i += 1;
            continue;
        }
        if skipped < skip {
            skipped += 1;
            i += 1;
            continue;
        }
        break;
    }
    Step::Argv {
        start: i,
        env,
        append_dynamic: false,
    }
}

/// `NAME=value` with a literal name.
pub(crate) fn assignment(w: &Word) -> Option<String> {
    let (name, _) = w.text.split_once('=')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    let valid = (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    (valid && !name.contains(MARK)).then(|| name.to_owned())
}

fn posix_shell(args: &[Word]) -> Step {
    let mut has_c = false;
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        let t = w.text.as_str();
        if w.dynamic {
            break;
        }
        if t == "--" || t == "-" {
            i += 1;
            break;
        }
        if t.starts_with("--") {
            i += if t == "--rcfile" || t == "--init-file" {
                2
            } else {
                1
            };
            continue;
        }
        if t.len() > 1 && (t.starts_with('-') || t.starts_with('+')) {
            let letters = &t[1..];
            if t.starts_with('-') && letters.contains('c') {
                has_c = true;
            }
            i += if letters.contains(['o', 'O']) { 2 } else { 1 };
            continue;
        }
        break;
    }
    if !has_c {
        // A script file or standard input.
        return Step::Unknown(UnknownReason::Indirect);
    }
    match args.get(i) {
        Some(w) => script(std::slice::from_ref(w), Shell::Posix),
        None => Step::Unknown(UnknownReason::Indirect),
    }
}

fn cmd(args: &[Word]) -> Step {
    for (i, w) in args.iter().enumerate() {
        let lower = w.text.to_lowercase();
        if lower.starts_with("/c") || lower.starts_with("/k") {
            let mut text = w.text[2..].to_owned();
            if !args[i + 1..].is_empty() {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(&join(&args[i + 1..]));
            }
            return Step::Script {
                text,
                shell: Shell::Cmd,
                computed: computed(&args[i..]),
            };
        }
        if !lower.starts_with('/') || w.dynamic {
            break;
        }
    }
    // Without `/c` or `/k`, cmd starts an interactive prompt.
    Step::Unknown(UnknownReason::Indirect)
}

const PS_VALUE: &[&str] = &[
    "executionpolicy",
    "windowstyle",
    "workingdirectory",
    "version",
    "configurationname",
    "inputformat",
    "outputformat",
    "settingsfile",
    "custompipename",
    "psconsolefile",
];
const PS_VALUE_SHORT: &[&str] = &["ep", "ex", "w", "wd", "v", "if", "of", "o"];
const PS_FLAGS: &[&str] = &[
    "noprofile",
    "nologo",
    "noninteractive",
    "noexit",
    "sta",
    "mta",
    "login",
    "interactive",
    "help",
    "nop",
    "noni",
];

fn powershell(args: &[Word], default_command: bool) -> Step {
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        let t = w.text.as_str();
        let is_opt = !w.dynamic && t.len() > 1 && (t.starts_with('-') || t.starts_with('/'));
        if !is_opt {
            break;
        }
        let name = t[1..].split(':').next().unwrap_or("").to_lowercase();
        if name == "-" {
            break;
        }
        if name == "c"
            || name == "cwa"
            || "command".starts_with(&name)
            || "commandwithargs".starts_with(&name) && name.len() > 7
        {
            return ps_script(&args[i + 1..]);
        }
        if name == "e" || name == "ec" || (name.len() >= 2 && "encodedcommand".starts_with(&name)) {
            return encoded(args.get(i + 1));
        }
        if name == "f" || (name.len() >= 2 && "file".starts_with(&name)) {
            return Step::Unknown(UnknownReason::Indirect);
        }
        if name == "encodedarguments" || name == "ea" {
            return Step::Unknown(UnknownReason::EncodedCommand);
        }
        if PS_VALUE_SHORT.contains(&name.as_str())
            || (name.len() >= 3 && PS_VALUE.iter().any(|v| v.starts_with(&name)))
        {
            i += 2;
            continue;
        }
        if name == "l"
            || name == "i"
            || name == "?"
            || (name.len() >= 3 && PS_FLAGS.iter().any(|f| f.starts_with(&name)))
        {
            i += 1;
            continue;
        }
        return Step::Unknown(UnknownReason::WrapperOption);
    }
    if i >= args.len() || !default_command {
        // An interactive prompt, or a script file (`pwsh` reads its first argument as a file).
        return Step::Unknown(UnknownReason::Indirect);
    }
    ps_script(&args[i..])
}

fn ps_script(rest: &[Word]) -> Step {
    if rest.is_empty() || (rest.len() == 1 && rest[0].text == "-") {
        return Step::Unknown(UnknownReason::Indirect);
    }
    script(rest, Shell::PowerShell)
}

/// Largest `-EncodedCommand` argument that is decoded.
const MAX_ENCODED: usize = 256 * 1024;

fn encoded(word: Option<&Word>) -> Step {
    let fail = Step::Unknown(UnknownReason::EncodedCommand);
    let Some(word) = word else {
        return fail;
    };
    if word.dynamic || word.text.len() > MAX_ENCODED {
        return fail;
    }
    let Ok(bytes) = STANDARD.decode(word.text.trim()) else {
        return fail;
    };
    if bytes.len() % 2 != 0 {
        return fail;
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    match String::from_utf16(&units) {
        Ok(text) => Step::Script {
            text,
            shell: Shell::PowerShell,
            computed: false,
        },
        Err(_) => fail,
    }
}

fn wsl(args: &[Word]) -> Step {
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        let t = w.text.as_str();
        if w.dynamic {
            return Step::Unknown(UnknownReason::WrapperOption);
        }
        match t {
            "-e" | "--exec" => return argv(i + 1),
            "--" => {
                return script(&args[i + 1..], Shell::Posix);
            }
            "-d" | "--distribution" | "-u" | "--user" | "--cd" | "--shell-type" => i += 2,
            "--system" => i += 1,
            _ if t.starts_with('-') => return Step::Unknown(UnknownReason::WrapperOption),
            _ => {
                return script(&args[i..], Shell::Posix);
            }
        }
    }
    Step::Unknown(UnknownReason::Indirect)
}

fn env(args: &[Word]) -> Step {
    let mut names = Vec::new();
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        let t = w.text.as_str();
        if w.dynamic && w.could_be_option() {
            return Step::Unknown(UnknownReason::WrapperOption);
        }
        match t {
            "-i" | "--ignore-environment" | "-0" | "--null" | "-" => i += 1,
            "-u" | "--unset" | "-C" | "--chdir" => i += 2,
            "-S" | "--split-string" => return script(&args[i + 1..], Shell::Posix),
            "--" => {
                i += 1;
                break;
            }
            _ if t.starts_with('-') => return Step::Unknown(UnknownReason::WrapperOption),
            _ => match assignment(w) {
                Some(name) => {
                    names.push(name);
                    i += 1;
                }
                None => break,
            },
        }
    }
    Step::Argv {
        start: i,
        env: names,
        append_dynamic: false,
    }
}

/// Whether a wrapper of this name, once it is known to start a program, may first download
/// and install a package or run one from the project's `node_modules`: that is code no rule
/// has looked at, whatever the program it then starts.
pub(crate) fn installs_packages(name: &str) -> bool {
    matches!(
        name,
        "npx" | "pnpx" | "bunx" | "npm" | "pnpm" | "yarn" | "bun"
    )
}

/// `watch` joins its words with spaces and hands them to `sh -c`, so the words are a
/// script; only `-x` runs them as they are.
fn watch(args: &[Word]) -> Step {
    const FLAGS: &[&str] = &[
        "-b",
        "--beep",
        "-c",
        "--color",
        "-C",
        "--no-color",
        "-d",
        "--differences",
        "-e",
        "--errexit",
        "-g",
        "--chgexit",
        "-p",
        "--precise",
        "-r",
        "--no-rerun",
        "-t",
        "--no-title",
        "-w",
        "--no-wrap",
        "-x",
        "--exec",
    ];
    let start = match prefix(
        args,
        FLAGS,
        &["-n", "--interval", "-q", "--equexit"],
        0,
        false,
    ) {
        Step::Argv { start, .. } => start,
        other => return other,
    };
    let exec = args[..start.min(args.len())]
        .iter()
        .any(|w| matches!(w.text.as_str(), "-x" | "--exec"));
    if exec {
        return argv(start);
    }
    match args.get(start..) {
        Some(rest) if !rest.is_empty() => script(rest, Shell::Posix),
        _ => Step::Unknown(UnknownReason::Indirect),
    }
}

/// `npm exec`, `npm x`, `pnpm exec`, `pnpm dlx`, `yarn exec`, `yarn dlx`, `bun x`: the same
/// as `npx`. Any other subcommand, or an option before it that is not known, leaves the
/// command to the rules.
fn package_runner(name: &str, args: &[Word]) -> Option<Step> {
    const VALUES: &[&str] = &[
        "--registry",
        "--prefix",
        "-C",
        "--dir",
        "--userconfig",
        "--workspace",
        "-w",
        "--filter",
        "--cwd",
        "--loglevel",
    ];
    const FLAGS: &[&str] = &[
        "-g",
        "--global",
        "-s",
        "--silent",
        "-q",
        "--quiet",
        "-ws",
        "--workspaces",
        "-r",
        "--recursive",
    ];
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        let t = w.text.as_str();
        if w.dynamic {
            return None;
        }
        if !t.starts_with('-') {
            break;
        }
        let option = t.split('=').next().unwrap_or(t);
        if FLAGS.contains(&t) {
            i += 1;
        } else if VALUES.contains(&option) {
            i += if option.len() < t.len() { 1 } else { 2 };
        } else {
            return None;
        }
    }
    let sub = args.get(i)?.text.to_lowercase();
    let runs = match name {
        "npm" => matches!(sub.as_str(), "exec" | "x"),
        "pnpm" | "yarn" => matches!(sub.as_str(), "exec" | "dlx"),
        "bun" => sub == "x",
        _ => false,
    };
    if !runs {
        return None;
    }
    let start = i + 1;
    Some(match npx(&args[start..]) {
        Step::Argv {
            start: inner,
            env,
            append_dynamic,
        } => Step::Argv {
            start: start + inner,
            env,
            append_dynamic,
        },
        other => other,
    })
}

fn npx(args: &[Word]) -> Step {
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        let t = w.text.as_str();
        if w.dynamic && w.could_be_option() {
            return Step::Unknown(UnknownReason::WrapperOption);
        }
        match t {
            "-y" | "--yes" | "--no" | "-q" | "--quiet" | "--no-install" => i += 1,
            "-p" | "--package" => i += 2,
            "-c" | "--call" => {
                return match args.get(i + 1) {
                    Some(w) => script(std::slice::from_ref(w), Shell::Posix),
                    None => Step::Unknown(UnknownReason::Indirect),
                };
            }
            "--" => {
                i += 1;
                break;
            }
            _ if t.starts_with("--package=") => i += 1,
            _ if t.starts_with('-') => return Step::Unknown(UnknownReason::WrapperOption),
            _ => break,
        }
    }
    if i >= args.len() {
        return Step::Unknown(UnknownReason::Indirect);
    }
    // `npx vercel@latest deploy` runs `vercel`; the version is dropped with the name.
    argv(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<Word> {
        list.iter().map(|t| Word::literal(t)).collect()
    }

    #[test]
    fn bash_c_gives_the_script() {
        assert_eq!(
            unwrap("bash", &words(&["-lc", "git push"])),
            Some(Step::Script {
                text: "git push".into(),
                shell: Shell::Posix,
                computed: false
            })
        );
        assert_eq!(
            unwrap("bash", &words(&["deploy.sh"])),
            Some(Step::Unknown(UnknownReason::Indirect))
        );
    }

    #[test]
    fn encoded_command_decodes_utf16() {
        let utf16: Vec<u8> = "git push"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let b64 = STANDARD.encode(utf16);
        assert_eq!(
            unwrap("powershell", &words(&["-NoProfile", "-enc", &b64])),
            Some(Step::Script {
                text: "git push".into(),
                shell: Shell::PowerShell,
                computed: false
            })
        );
        assert_eq!(
            unwrap("powershell", &words(&["-e", "not base64!"])),
            Some(Step::Unknown(UnknownReason::EncodedCommand))
        );
    }

    #[test]
    fn prefixes_skip_their_options() {
        assert_eq!(
            unwrap("timeout", &words(&["-s", "KILL", "30", "git", "push"])),
            Some(argv(3))
        );
        assert_eq!(
            unwrap("sudo", &words(&["-u", "root", "X=1", "git", "push"])),
            Some(Step::Argv {
                start: 3,
                env: vec!["X".into()],
                append_dynamic: false
            })
        );
        assert_eq!(
            unwrap("sudo", &words(&["--weird", "git"])),
            Some(Step::Unknown(UnknownReason::WrapperOption))
        );
    }
}

//! From a command line to a [`Verdict`]: lexing, opening wrappers, matching rules.

use crate::env_set::{COMPUTED_NAME, add_env, env_set_by};
use crate::lex::{self, MARK, RawCommand, Word, deeper, names_network_path};
use crate::matcher::{self, display};
use crate::nested::{self, Inner};
use crate::rules::{ProgramSpec, RuleSet};
use crate::wrappers::{self, Step};
use crate::{
    Arg, Class, CommandWords, MAX_COMMAND_BYTES, ParseError, Part, Shell, UnknownReason, Verdict,
};

/// Words that start or end a compound command in `sh` and carry no program.
const RESERVED: &[&str] = &[
    "!", "{", "}", "then", "do", "else", "elif", "if", "while", "until", "fi", "done",
];

/// Whether `sh` reads the word as a reserved word: only when no part of it is quoted or
/// escaped, since `'if'` or `\{` names a program.
pub(crate) fn is_reserved(w: &Word, shell: Shell) -> bool {
    shell == Shell::Posix && !w.dynamic && !w.quoted && RESERVED.contains(&w.text.as_str())
}

/// The program name as it is looked up: no folder, no `.exe`/`.cmd`/`.bat`/`.com`,
/// no `@version`, lower case.
pub(crate) fn normalize(text: &str) -> String {
    let unified = text.replace('\\', "/");
    let last = unified.rsplit('/').next().unwrap_or(&unified);
    let mut name = last.trim_end_matches(['.', ' ']).to_lowercase();
    if let Some(at) = name.find('@')
        && at > 0
    {
        name.truncate(at);
    }
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if name.len() > ext.len() && name.ends_with(ext) {
            name.truncate(name.len() - ext.len());
            break;
        }
    }
    name
}

/// Why a program named by a path is not the program its name says: a relative path may be
/// a project file (`./npm`), an absolute one any file (`C:/tmp/cargo.exe`).
fn program_path(text: &str) -> Option<UnknownReason> {
    if !text.contains(['/', '\\']) {
        return None;
    }
    Some(if is_relative_path(text) {
        UnknownReason::RelativeProgram
    } else {
        UnknownReason::AbsoluteProgram
    })
}

/// A path with a folder that is not absolute: `./git`, `tools/git.exe`.
fn is_relative_path(text: &str) -> bool {
    if !text.contains(['/', '\\']) {
        return false;
    }
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    !(text.starts_with(['/', '\\', '~']) || drive)
}

impl RuleSet {
    /// Classifies a command line that `shell` will run.
    pub fn classify(&self, command: &str, shell: Shell) -> Verdict {
        let mut parts = Vec::new();
        if command.len() > MAX_COMMAND_BYTES {
            parts.push(Part::unknown(
                UnknownReason::Parse(ParseError::TooLong),
                &[],
                Vec::new(),
            ));
        } else {
            self.classify_text(command, shell, 0, &[], &[], &mut parts);
        }
        if parts.is_empty() {
            parts.push(Part::unknown(UnknownReason::Empty, &[], Vec::new()));
        }
        let mut class = &parts[0].class;
        for part in &parts {
            if part.class.is_stricter_than(class) {
                class = &part.class;
            }
        }
        Verdict {
            class: class.clone(),
            parts,
        }
    }

    /// `env` names the variables set for this text by the command around it: a variable set
    /// before `bash -c` reaches every command inside.
    fn classify_text(
        &self,
        text: &str,
        shell: Shell,
        depth: usize,
        via: &[String],
        env: &[String],
        parts: &mut Vec<Part>,
    ) {
        let lexed = match shell {
            Shell::Posix => lex::posix::parse(text, depth),
            Shell::Cmd => lex::cmd::parse(text, depth),
            Shell::PowerShell => lex::powershell::parse(text, depth),
        };
        match lexed {
            Ok(commands) => {
                // A variable set by one statement stays set for the statements after it.
                let mut set = env.to_vec();
                for command in commands {
                    let (names, computed) = env_set_by(&command, shell);
                    if computed {
                        parts.push(Part::unknown(
                            UnknownReason::UnsafeEnvironment,
                            via,
                            Vec::new(),
                        ));
                    }
                    self.classify_command(command, shell, depth, via, &set, true, parts);
                    for name in names {
                        add_env(&mut set, name);
                    }
                    if computed {
                        // The name is not known, so every later command may run with any
                        // variable changed.
                        add_env(&mut set, COMPUTED_NAME.to_owned());
                    }
                }
            }
            Err(e) => parts.push(Part::unknown(UnknownReason::Parse(e), via, Vec::new())),
        }
    }

    /// `grammar`: the words come from the shell's own text, where reserved words are shell
    /// grammar; a vector of arguments another program starts (`find -exec`) has none.
    #[allow(clippy::too_many_arguments)]
    fn classify_command(
        &self,
        raw: RawCommand,
        shell: Shell,
        depth: usize,
        via: &[String],
        inherited: &[String],
        grammar: bool,
        parts: &mut Vec<Part>,
    ) {
        if raw.net_redirect {
            parts.push(Part::unknown(
                UnknownReason::NetworkRedirect,
                via,
                Vec::new(),
            ));
        }
        if raw.dynamic_redirect {
            parts.push(Part::unknown(
                UnknownReason::NetworkRedirect,
                via,
                vec![COMPUTED_NAME.to_owned()],
            ));
        }
        if raw.expands_before_split {
            parts.push(Part::unknown(
                UnknownReason::Indirect,
                via,
                vec!["%".to_owned()],
            ));
        }
        if raw.unreadable {
            parts.push(Part::unknown(
                UnknownReason::Parse(ParseError::Unsupported),
                via,
                Vec::new(),
            ));
        }
        let mut words = raw.words;
        // Words before `at` are read; moving it instead of removing them keeps a long chain
        // of keywords and prefixes linear.
        let mut at = 0usize;
        let mut env: Vec<String> = inherited.to_vec();
        let mut via = via.to_vec();
        // Reserved words are shell grammar only before the first wrapper: `env if` runs a
        // program named `if`. The `time` keyword is grammar itself, so `time ! cmd` goes on.
        let mut grammar = grammar;
        // Every variable assigned here, repeated or not: the list for later commands keeps
        // each name once, but each assignment changes the variable again.
        let mut assigned: Vec<String> = Vec::new();
        loop {
            let mut start = at;
            while let Some(w) = words.get(start) {
                if grammar && is_reserved(w, shell) {
                    start += 1;
                } else if shell == Shell::Posix
                    && let Some(name) = wrappers::assignment(w)
                {
                    if arithmetic_payload(&w.text[name.len() + 1..]) {
                        parts.push(Part::unknown(
                            UnknownReason::Indirect,
                            &via,
                            vec![display(w)],
                        ));
                    }
                    add_env(&mut env, name.clone());
                    assigned.push(name);
                    start += 1;
                } else if shell == Shell::PowerShell
                    && w.dynamic
                    && words
                        .get(start + 1)
                        .is_some_and(|n| is_ps_assignment(&n.text))
                {
                    // `$x = git rev-parse HEAD`: the command is on the right.
                    start += 2;
                } else {
                    break;
                }
            }
            at = start;
            let Some(first) = words.get(at) else {
                // Only assignments: a variable the shell already exports (`PATH`, `PAGER`)
                // changes for every later command.
                if let Some(name) = assigned.iter().find(|e| self.env_is_unsafe(e, None)) {
                    parts.push(Part::unknown(
                        UnknownReason::UnsafeEnvironment,
                        &via,
                        vec![name.clone()],
                    ));
                }
                return;
            };
            if first.dynamic {
                parts.push(Part::unknown(
                    UnknownReason::DynamicProgram,
                    &via,
                    vec![display(first)],
                ));
                return;
            }
            let name = normalize(&first.text);
            let keyword = shell == Shell::Posix && !first.quoted && first.text == "time";
            match wrappers::unwrap(&name, &words[at + 1..]) {
                None => break,
                Some(Step::Argv {
                    start,
                    env: more,
                    append_dynamic,
                }) => {
                    if wrappers::installs_packages(&name) {
                        parts.push(Part::unknown(
                            UnknownReason::Indirect,
                            &via,
                            vec![name.clone()],
                        ));
                    }
                    via.push(name);
                    for name in more {
                        add_env(&mut env, name.clone());
                        assigned.push(name);
                    }
                    grammar = grammar && keyword;
                    at = (at + 1 + start).min(words.len());
                    if append_dynamic && at < words.len() {
                        words.push(Word::placeholder());
                    }
                }
                Some(Step::Script {
                    text,
                    shell: inner,
                    computed,
                }) => {
                    if wrappers::installs_packages(&name) {
                        parts.push(Part::unknown(
                            UnknownReason::Indirect,
                            &via,
                            vec![name.clone()],
                        ));
                    }
                    if computed || text.contains(MARK) {
                        // A value of the outer shell becomes source text of the inner one,
                        // where it may add a command, a pipe or a redirection.
                        parts.push(Part::unknown(
                            UnknownReason::Indirect,
                            &via,
                            vec![name.clone()],
                        ));
                    }
                    via.push(name);
                    match deeper(depth) {
                        Ok(d) => self.classify_text(&text, inner, d, &via, &env, parts),
                        Err(e) => {
                            parts.push(Part::unknown(UnknownReason::Parse(e), &via, Vec::new()));
                        }
                    }
                    return;
                }
                Some(Step::Unknown(reason)) => {
                    parts.push(Part::unknown(reason, &via, vec![name]));
                    return;
                }
            }
        }
        let words = &words[at..];
        let name = normalize(&words[0].text);
        parts.push(self.decide(&words[0], &words[1..], &env, via.clone()));
        self.classify_nested(&name, &words[1..], shell, depth, &via, &env, parts);
    }

    /// Reads the programs that `program` starts from its arguments (`find -exec`, `fd -x`,
    /// `git grep -O`) as parts of their own, reached through `program`.
    #[allow(clippy::too_many_arguments)]
    fn classify_nested(
        &self,
        program: &str,
        args: &[Word],
        shell: Shell,
        depth: usize,
        via: &[String],
        env: &[String],
        parts: &mut Vec<Part>,
    ) {
        let fallback = ProgramSpec::unknown_program();
        let spec = self.spec(program).unwrap_or(&fallback);
        let scan = matcher::scan(spec, args);
        let inner = nested::inner_commands(program, args, &scan);
        if inner.is_empty() {
            return;
        }
        let mut via = via.to_vec();
        via.push(program.to_owned());
        let depth = match deeper(depth) {
            Ok(d) => d,
            Err(e) => {
                parts.push(Part::unknown(UnknownReason::Parse(e), &via, Vec::new()));
                return;
            }
        };
        for command in inner {
            match command {
                Inner::Argv(words) => {
                    let raw = RawCommand {
                        words,
                        ..RawCommand::default()
                    };
                    self.classify_command(raw, shell, depth, &via, env, false, parts);
                }
                Inner::Script(text) => {
                    self.classify_text(&text, Shell::Posix, depth, &via, env, parts);
                }
                Inner::Unknown(reason) => {
                    parts.push(Part::unknown(reason, &via, vec![program.to_owned()]));
                }
            }
        }
    }

    fn decide(&self, program: &Word, args: &[Word], env: &[String], via: Vec<String>) -> Part {
        let name = normalize(&program.text);
        let fallback = ProgramSpec::unknown_program();
        let spec = self.spec(&name).unwrap_or(&fallback);
        let scan = matcher::scan(spec, args);
        let command = CommandWords {
            program: name.clone(),
            args: args
                .iter()
                .map(|w| Arg {
                    text: display(w),
                    dynamic: w.dynamic,
                })
                .collect(),
            // The toolchain selector stays a word of the command for the owner's rules: a
            // rule written for `cargo` with no subcommand does not cover `cargo +nightly`.
            positionals: if scan.toolchain {
                std::iter::once(0)
                    .chain(scan.positionals.iter().copied())
                    .collect()
            } else {
                scan.positionals.clone()
            },
            // A rule that allows `cargo test` was written for the default toolchain: with
            // `+nightly` in front no word counts as certain, so only a stricter rule reads it.
            certain: if scan.toolchain {
                0
            } else {
                scan.first_unknown_at.unwrap_or(scan.positionals.len())
            },
            env: env.to_vec(),
        };

        let mut outward: Option<matcher::Hit<'_>> = None;
        let mut safe: Option<matcher::Hit<'_>> = None;
        let mut matched = Vec::new();
        for rule in self.rules_for(&name) {
            let Some(hit) = matcher::evaluate(rule, spec, args, &scan) else {
                continue;
            };
            matched.push(rule.id.clone());
            if hit.rule.class == Class::Safe {
                safe.get_or_insert(hit);
                continue;
            }
            let better = match &outward {
                None => true,
                Some(best) => {
                    (hit.certain, hit.evidence.len()) > (best.certain, best.evidence.len())
                }
            };
            if better {
                outward = Some(hit);
            }
        }

        let path = program_path(&program.text);
        let evidence = |hit: &matcher::Hit<'_>| {
            let mut words = vec![name.clone()];
            words.extend(hit.evidence.iter().cloned());
            words
        };
        if let Some(hit) = outward {
            return Part {
                class: hit.rule.class.clone(),
                rule: Some(hit.rule.id.clone()),
                matched,
                evidence: evidence(&hit),
                via,
                reason: None,
                command: Some(command),
            };
        }
        if let Some(hit) = safe {
            let demoted = if scan.unsafe_option || scan.toolchain {
                // Another toolchain runs another compiler, which no rule here has read.
                Some(UnknownReason::UnsafeOption)
            } else if env.iter().any(|e| self.env_is_unsafe(e, Some(spec))) {
                Some(UnknownReason::UnsafeEnvironment)
            } else if std::iter::once(program)
                .chain(args)
                .any(|w| names_network_path(&w.text))
            {
                Some(UnknownReason::NetworkPath)
            } else if evaluates_text(&name, args) {
                Some(UnknownReason::Indirect)
            } else {
                path
            };
            return match demoted {
                Some(reason) => Part {
                    matched,
                    command: Some(command),
                    ..Part::unknown(reason, &via, evidence(&hit))
                },
                None => Part {
                    class: Class::Safe,
                    rule: Some(hit.rule.id.clone()),
                    matched,
                    evidence: evidence(&hit),
                    via,
                    reason: None,
                    command: Some(command),
                },
            };
        }
        let first = scan.positionals.first().and_then(|&i| args.get(i));
        let turned_off = self
            .rules_for(&name)
            .find_map(|rule| matcher::turned_off_by(rule, spec, args, &scan));
        let unknown_subcommand = first.is_some_and(|w| {
            !spec.known_subcommands.is_empty()
                && !spec.known_subcommands.contains(&w.text.to_lowercase())
        });
        let network = std::iter::once(program)
            .chain(args)
            .any(|w| names_network_path(&w.text));
        let reason = if network {
            // Read before the path of the program: a part with a network path is never one
            // an allowing rule may decide.
            UnknownReason::NetworkPath
        } else if scan.unsafe_option || scan.toolchain {
            UnknownReason::UnsafeOption
        } else if let Some(reason) = path {
            reason
        } else if turned_off.is_some() {
            UnknownReason::UnsafeArgument
        } else if first.is_some_and(|w| w.dynamic) {
            UnknownReason::DynamicSubcommand
        } else if scan.first_unknown_at == Some(0) {
            UnknownReason::UnknownOption
        } else if unknown_subcommand {
            UnknownReason::UnknownSubcommand
        } else {
            UnknownReason::NotListed
        };
        let mut shown = vec![name];
        if let Some(word) = turned_off.filter(|_| reason == UnknownReason::UnsafeArgument) {
            shown.push(word);
        } else if let Some(w) = first {
            shown.push(display(w));
        }
        Part {
            command: Some(command),
            ..Part::unknown(reason, &via, shown)
        }
    }
}

impl RuleSet {
    /// Whether a variable set before a command may change what it runs: listed for every
    /// program, or for this program.
    fn env_is_unsafe(&self, name: &str, spec: Option<&ProgramSpec>) -> bool {
        // A name only known at run time, or one past the limit, may be any of them.
        if name == COMPUTED_NAME {
            return true;
        }
        let upper = name.to_uppercase();
        self.unsafe_env
            .iter()
            .chain(spec.map_or(&[][..], |s| &s.unsafe_env[..]))
            .any(|p| upper.starts_with(p.as_str()))
    }
}

/// A value that runs a command once bash reads it as a number: an array subscript
/// (`a[$(cmd)]`) is expanded when arithmetic reaches it, and `$(` or a backtick kept as text
/// in one variable can become such a subscript in another.
fn arithmetic_payload(value: &str) -> bool {
    value.contains("$(")
        || value.contains('`')
        || (value.contains('[') && value.contains(['$', MARK]))
}

/// `test`, `[`, `[[` and `printf` that make bash evaluate a word as code: `-v` takes a
/// variable name whose subscript is expanded, and `[[ … -eq … ]]` evaluates both sides as
/// arithmetic, so a variable or a subscript there may run a command. Only number literals
/// are read as certain.
fn evaluates_text(program: &str, args: &[Word]) -> bool {
    const ARITHMETIC: &[&str] = &["-eq", "-ne", "-lt", "-le", "-gt", "-ge"];
    if !matches!(program, "test" | "[" | "[[" | "printf") {
        return false;
    }
    let plain_name = |w: Option<&Word>| {
        w.is_some_and(|w| {
            !w.dynamic
                && !w.text.is_empty()
                && w.text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    if args
        .iter()
        .enumerate()
        .any(|(i, w)| w.text == "-v" && !plain_name(args.get(i + 1)))
    {
        return true;
    }
    if program != "[[" {
        return false;
    }
    let literal = |w: Option<&Word>| {
        w.is_some_and(|w| {
            let digits = w.text.strip_prefix('-').unwrap_or(&w.text);
            !w.dynamic && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
        })
    };
    args.iter().enumerate().any(|(i, w)| {
        ARITHMETIC.contains(&w.text.as_str())
            && !(i > 0 && literal(args.get(i - 1)) && literal(args.get(i + 1)))
    })
}

fn is_ps_assignment(text: &str) -> bool {
    matches!(text, "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "??=")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_normalized() {
        assert_eq!(normalize(r"C:\Program Files\Git\cmd\GIT.EXE"), "git");
        assert_eq!(normalize("/usr/bin/curl"), "curl");
        assert_eq!(normalize("gh.cmd"), "gh");
        assert_eq!(normalize("vercel@latest"), "vercel");
        assert_eq!(normalize("git.exe. "), "git");
        assert_eq!(
            normalize("Microsoft.PowerShell.Utility\\Invoke-WebRequest"),
            "invoke-webrequest"
        );
    }

    #[test]
    fn relative_paths() {
        assert!(is_relative_path("./git"));
        assert!(is_relative_path(r"tools\git.exe"));
        assert!(!is_relative_path("/usr/bin/git"));
        assert!(!is_relative_path(r"C:\Git\git.exe"));
        assert!(!is_relative_path("git"));
    }
}

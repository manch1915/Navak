//! Matching one simple command against one rule.
//!
//! Every check answers yes, no or maybe. "Maybe" comes from words only known at run time
//! and from options whose arity is unknown. An outward rule fires on "maybe" (a stricter
//! answer is the safe mistake); a `safe` rule fires only on "yes".

use std::net::IpAddr;

use crate::Class;
use crate::lex::{MARK, Word};
use crate::rules::{ProgramSpec, Rule, Target};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tri {
    No,
    Maybe,
    Yes,
}

/// Where the subcommand and the plain arguments are among a program's arguments.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    /// Indices of words that are not options or option values.
    pub(crate) positionals: Vec<usize>,
    /// How many positionals had been seen when the first option of unknown arity came.
    pub(crate) first_unknown_at: Option<usize>,
    /// An option from the program's `unsafe_options` list is present.
    pub(crate) unsafe_option: bool,
    /// A Rustup toolchain selector (`+nightly`) came first; it is not a positional.
    pub(crate) toolchain: bool,
}

/// A rule that fired.
#[derive(Debug)]
pub(crate) struct Hit<'r> {
    pub(crate) rule: &'r Rule,
    pub(crate) certain: bool,
    pub(crate) evidence: Vec<String>,
}

/// Shows a word on the card: pieces known only at run time become `…`.
pub(crate) fn display(word: &Word) -> String {
    word.text.replace(MARK, "…")
}

fn is_option(word: &Word) -> bool {
    !word.dynamic && word.text.len() > 1 && word.text.starts_with('-')
}

/// The option name without an attached value: `--git-dir=x` → `--git-dir`,
/// PowerShell `-Method:Post` → `-Method`.
fn option_name<'a>(text: &'a str, spec: &ProgramSpec) -> &'a str {
    let sep: &[char] = if spec.powershell_params {
        &[':', '=']
    } else {
        &['=']
    };
    text.split(sep).next().unwrap_or(text)
}

/// Whether an option as written names the option in a list.
fn names_option(written: &str, listed: &str, spec: &ProgramSpec) -> bool {
    if spec.powershell_params {
        let w = written.to_lowercase();
        let l = listed.to_lowercase();
        w == l || (w.len() >= 2 && w.starts_with('-') && l.starts_with(&w))
    } else {
        written == listed
    }
}

/// Finds subcommand words and option values among the arguments.
pub(crate) fn scan(spec: &ProgramSpec, args: &[Word]) -> Scan {
    let mut out = Scan::default();
    let mut i = 0usize;
    let mut options_done = false;
    while let Some(w) = args.get(i) {
        i += 1;
        if options_done {
            out.positionals.push(i - 1);
            continue;
        }
        if spec.toolchain_selector
            && i == 1
            && !w.dynamic
            && let Some(toolchain) = w.text.strip_prefix('+')
            && !toolchain.is_empty()
        {
            // `cargo +nightly publish`: Rustup reads the word, the subcommand follows.
            // A toolchain named by a path runs whatever compiler sits there.
            if toolchain.contains(['/', '\\']) {
                out.unsafe_option = true;
            }
            out.toolchain = true;
            continue;
        }
        if w.could_be_option() {
            // `--config=$(…)`: the value is not known, but the option is.
            let name = option_name(&w.text, spec);
            let checked =
                out.positionals.is_empty() || spec.options_anywhere || spec.unsafe_options_anywhere;
            if checked
                && name.starts_with('-')
                && !name.contains(MARK)
                && spec
                    .unsafe_options
                    .iter()
                    .any(|o| names_option(name, o, spec))
            {
                out.unsafe_option = true;
            }
            out.first_unknown_at.get_or_insert(out.positionals.len());
            out.positionals.push(i - 1);
            continue;
        }
        if !is_option(w) {
            out.positionals.push(i - 1);
            continue;
        }
        if w.text == "--" {
            options_done = true;
            continue;
        }
        if !spec.options_anywhere && !out.positionals.is_empty() {
            // An option of the subcommand, read by the rule checks; a program that takes
            // its global options anywhere still has its unsafe ones checked.
            if spec.unsafe_options_anywhere {
                let name = option_name(&w.text, spec);
                out.unsafe_option |= spec
                    .unsafe_options
                    .iter()
                    .any(|o| names_option(name, o, spec));
            }
            continue;
        }
        let name = option_name(&w.text, spec);
        let attached = name.len() < w.text.len();
        if spec
            .unsafe_options
            .iter()
            .any(|o| names_option(name, o, spec))
        {
            out.unsafe_option = true;
        }
        if spec
            .value_options
            .iter()
            .any(|o| names_option(name, o, spec))
        {
            if !attached {
                i += 1;
            }
        } else if !spec.flags.iter().any(|o| names_option(name, o, spec)) {
            out.first_unknown_at.get_or_insert(out.positionals.len());
        }
    }
    out
}

/// Whether an argument as written matches an option pattern from a rule.
///
/// A pattern ending in `*` matches by prefix; `--name` also matches `--name=value`; a
/// one-letter pattern `-f` also matches inside a cluster `-fu`; PowerShell parameters match
/// in any case and by prefix.
fn matches_pattern(arg: &str, pattern: &str, spec: &ProgramSpec) -> bool {
    let ps = spec.powershell_params;
    let (a, p) = if ps {
        (arg.to_lowercase(), pattern.to_lowercase())
    } else {
        (arg.to_owned(), pattern.to_owned())
    };
    if let Some(prefix) = p.strip_suffix('*') {
        return a.starts_with(prefix);
    }
    if a == p || a.starts_with(&format!("{p}=")) {
        return true;
    }
    if ps {
        let name = a.split(':').next().unwrap_or(&a);
        return name.len() >= 2 && name.starts_with('-') && p.starts_with(name);
    }
    let mut pc = p.chars();
    if let (Some('-'), Some(letter), None) = (pc.next(), pc.next(), pc.next())
        && letter != '-'
        && a.starts_with('-')
        && !a.starts_with("--")
        && a.len() > 2
    {
        return a[1..].contains(letter);
    }
    false
}

fn any_option(args: &[Word], patterns: &[String], spec: &ProgramSpec) -> (Tri, Vec<String>) {
    let mut maybe = false;
    for w in args {
        if w.dynamic {
            maybe |= w.could_be_option();
            continue;
        }
        if patterns.iter().any(|p| matches_pattern(&w.text, p, spec)) {
            return (Tri::Yes, vec![display(w)]);
        }
    }
    (if maybe { Tri::Maybe } else { Tri::No }, Vec::new())
}

fn option_value(
    args: &[Word],
    names: &[String],
    values: &[String],
    spec: &ProgramSpec,
) -> (Tri, Vec<String>) {
    let ps = spec.powershell_params;
    let mut maybe = false;
    let check = |value: &str| values.iter().any(|v| *v == value.to_lowercase());
    for (idx, w) in args.iter().enumerate() {
        if w.dynamic {
            maybe |= w.could_be_option();
            continue;
        }
        for name in names {
            let written = option_name(&w.text, spec);
            let next = || args.get(idx + 1);
            let found: Option<Result<String, ()>> = if names_option(&w.text, name, spec) {
                // The value is the next word.
                match next() {
                    Some(n) if n.dynamic => Some(Err(())),
                    Some(n) => Some(Ok(n.text.clone())),
                    None => None,
                }
            } else if written.len() < w.text.len() && names_option(written, name, spec) {
                // `--request=POST`, `-Method:Post`.
                Some(Ok(w.text[written.len() + 1..].to_owned()))
            } else if !ps
                && name.len() == 2
                && !name.starts_with("--")
                && w.text.starts_with(name.as_str())
            {
                // `-XPOST`.
                Some(Ok(w.text[name.len()..].to_owned()))
            } else {
                None
            };
            match found {
                Some(Err(())) => maybe = true,
                Some(Ok(value)) if check(&value) => {
                    return (Tri::Yes, vec![display(w), value]);
                }
                _ => {}
            }
        }
    }
    (if maybe { Tri::Maybe } else { Tri::No }, Vec::new())
}

fn is_remote_path(s: &str) -> bool {
    if s.starts_with("rsync://") || s.contains("::") {
        return true;
    }
    match s.split_once(':') {
        Some((host, _)) => {
            let drive = host.len() == 1 && host.chars().all(|c| c.is_ascii_alphabetic());
            !host.is_empty() && !drive && !host.contains(['/', '\\'])
        }
        None => false,
    }
}

fn is_loopback(s: &str) -> bool {
    let rest = s.split_once("://").map_or(s, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = if hostport.starts_with('[') {
        hostport.split(']').next().map_or(hostport, |h| &h[1..])
    } else {
        hostport.split(':').next().unwrap_or(hostport)
    }
    .to_lowercase();
    if host.is_empty() || host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    // Only an address that parses: `127.evil.example` is a name like any other.
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback() || v4.is_unspecified(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Options that send a request somewhere other than the host in its URL: a proxy, a
/// name resolved to another address, a config file that may set either, a socket.
const REROUTING: &[&str] = &[
    "-x",
    "--proxy*",
    "--preproxy*",
    "--socks*",
    "--resolve*",
    "--connect-to*",
    "--doh-url*",
    "-K",
    "--config*",
    "--unix-socket*",
    "--abstract-unix-socket*",
];

fn target(kind: Target, args: &[Word], positionals: &[usize], skip: usize) -> (Tri, Vec<String>) {
    let words: Vec<&Word> = positionals
        .iter()
        .skip(skip)
        .filter_map(|&i| args.get(i))
        .collect();
    let mut maybe = false;
    for w in &words {
        if w.dynamic {
            maybe = true;
            continue;
        }
        let hit = match kind {
            Target::RemoteHostPath => is_remote_path(&w.text),
            Target::ExternalUrl => !is_loopback(&w.text),
        };
        if hit {
            return (Tri::Yes, vec![display(w)]);
        }
    }
    if kind == Target::ExternalUrl {
        let plain = ProgramSpec::default();
        if let Some(w) = args.iter().find(|w| {
            !w.dynamic
                && REROUTING
                    .iter()
                    .any(|p| matches_pattern(&w.text, p, &plain))
        }) {
            return (Tri::Yes, vec![display(w)]);
        }
    }
    if kind == Target::ExternalUrl && words.is_empty() {
        // No address on the command line: it may come from a config file.
        maybe = true;
    }
    (if maybe { Tri::Maybe } else { Tri::No }, Vec::new())
}

fn subcommand(alt: &[String], args: &[Word], scan: &Scan) -> (Tri, Vec<String>) {
    let n = alt.len();
    let certain_scan = scan.first_unknown_at.is_none_or(|k| k >= n);
    let first: Vec<&Word> = scan
        .positionals
        .iter()
        .take(n)
        .filter_map(|&i| args.get(i))
        .collect();
    let any_dynamic = first.iter().any(|w| w.dynamic);
    if certain_scan && !any_dynamic {
        let equal = first.len() == n
            && first
                .iter()
                .zip(alt)
                .all(|(w, a)| w.text.to_lowercase() == *a);
        return if equal {
            (Tri::Yes, first.iter().map(|w| display(w)).collect())
        } else {
            (Tri::No, Vec::new())
        };
    }
    // Where the subcommand starts is not certain: it may be any later word in order.
    let mut want = alt.iter().peekable();
    let mut seen = Vec::new();
    for w in args {
        if let Some(next) = want.peek()
            && !w.dynamic
            && w.text.to_lowercase() == **next
        {
            seen.push(display(w));
            want.next();
        }
    }
    if want.peek().is_none() {
        (Tri::Maybe, seen)
    } else {
        (Tri::No, Vec::new())
    }
}

/// Checks one rule; returns the hit when it fires.
pub(crate) fn evaluate<'r>(
    rule: &'r Rule,
    spec: &ProgramSpec,
    args: &[Word],
    scan: &Scan,
) -> Option<Hit<'r>> {
    evaluate_with(rule, spec, args, scan, true)
}

/// For a `safe` rule that did not fire: the word of its `unless_any` list that kept it
/// from firing (`…` for a word only known at run time that may be such an option), when
/// the rule would fire without that list. Tells "this program was told to run something
/// else" apart from "no rule names this".
pub(crate) fn turned_off_by(
    rule: &Rule,
    spec: &ProgramSpec,
    args: &[Word],
    scan: &Scan,
) -> Option<String> {
    if rule.class != Class::Safe || rule.unless_any.is_empty() {
        return None;
    }
    evaluate_with(rule, spec, args, scan, false)?;
    match any_option(args, &rule.unless_any, spec) {
        (Tri::Yes, words) => Some(words.into_iter().next().unwrap_or_default()),
        (Tri::Maybe, _) => Some("…".to_owned()),
        (Tri::No, _) => None,
    }
}

fn evaluate_with<'r>(
    rule: &'r Rule,
    spec: &ProgramSpec,
    args: &[Word],
    scan: &Scan,
    check_unless: bool,
) -> Option<Hit<'r>> {
    let safe = rule.class == Class::Safe;
    let mut tri = Tri::Yes;
    let mut evidence = Vec::new();
    let mut path_len = 0usize;

    if !rule.subcommands.is_empty() {
        let mut best = (Tri::No, Vec::new());
        for alt in &rule.subcommands {
            let result = subcommand(alt, args, scan);
            if result.0 > best.0 {
                path_len = alt.len();
                best = result;
            }
        }
        if rule.exact_subcommand && best.0 != Tri::No {
            // A word past the subcommand that may not be an option's value makes it another
            // command (`git remote add`); a word whose text is not known leaves it uncertain.
            if scan.positionals.len() > path_len {
                best.0 = Tri::No;
            } else if args.iter().any(|w| w.dynamic) {
                best.0 = best.0.min(Tri::Maybe);
            }
        }
        tri = tri.min(best.0);
        evidence.extend(best.1);
    }

    if !rule.except_subcommands.is_empty() {
        let first = scan.positionals.first().and_then(|&i| args.get(i));
        let t = match first {
            Some(w) if w.dynamic => Tri::Maybe,
            Some(w) if rule.except_subcommands.contains(&w.text.to_lowercase()) => Tri::No,
            Some(w) => {
                evidence.push(display(w));
                Tri::Yes
            }
            None => Tri::Yes,
        };
        tri = tri.min(t);
    }

    if !rule.when_any.is_empty() {
        let (t, ev) = any_option(args, &rule.when_any, spec);
        tri = tri.min(t);
        evidence.extend(ev);
    }

    if check_unless && !rule.unless_any.is_empty() {
        let (t, _) = any_option(args, &rule.unless_any, spec);
        tri = tri.min(match t {
            Tri::Yes => Tri::No,
            Tri::Maybe => Tri::Maybe,
            Tri::No => Tri::Yes,
        });
    }

    if let Some(ov) = &rule.option_values {
        let (t, ev) = option_value(args, &ov.names, &ov.values, spec);
        tri = tri.min(t);
        evidence.extend(ev);
    }

    if let Some(kind) = rule.target {
        let (t, ev) = target(kind, args, &scan.positionals, path_len);
        tri = tri.min(t);
        evidence.extend(ev);
    }

    match tri {
        Tri::No => None,
        Tri::Maybe if safe => None,
        _ => Some(Hit {
            rule,
            certain: tri == Tri::Yes,
            evidence,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths() {
        assert!(is_remote_path("user@host:/srv"));
        assert!(is_remote_path("host:"));
        assert!(is_remote_path("rsync://host/m"));
        assert!(!is_remote_path(r"C:\Users\x"));
        assert!(!is_remote_path("./dir/a:b"));
        assert!(!is_remote_path("plain"));
    }

    #[test]
    fn loopback_hosts() {
        assert!(is_loopback("http://localhost:3000/api"));
        assert!(is_loopback("127.0.0.1:8080"));
        assert!(is_loopback("http://[::1]/x"));
        assert!(is_loopback("http://user@app.localhost/x"));
        assert!(!is_loopback("https://api.example.com/hook"));
        assert!(!is_loopback("http://localhost.evil.com/"));
        assert!(!is_loopback("http://127.evil.example/"));
        assert!(!is_loopback("http://127.0.0.1.evil.example/"));
        assert!(is_loopback("http://[::ffff:127.0.0.1]/"));
        assert!(is_loopback("http://0.0.0.0:80/"));
    }

    #[test]
    fn option_patterns() {
        let posix = ProgramSpec::default();
        assert!(matches_pattern("-fu", "-f", &posix));
        assert!(!matches_pattern("--follow-tags", "-f", &posix));
        assert!(matches_pattern(
            "--force-with-lease=main",
            "--force-with-lease*",
            &posix
        ));
        assert!(matches_pattern("--data=x", "--data", &posix));
        let ps = ProgramSpec {
            powershell_params: true,
            ..ProgramSpec::default()
        };
        assert!(matches_pattern("-BODY", "-Body", &ps));
        assert!(matches_pattern("-bo:x", "-Body", &ps));
        assert!(!matches_pattern("-b", "-Uri", &ps));
    }
}

//! The files a held command sends: pinned when it is held, checked before it runs.
//!
//! The card shows the command line; a command that takes its content from a file (`gh pr
//! create --body-file notes.md`, `curl -d @payload.json`, `scp report.pdf host:`) would send
//! whatever the file holds when it runs. So when such a command is held, the engine records a
//! SHA-256 of every file it reads its payload from, as the options the classifier's programs
//! take name them, and the sender refuses to run it when one of them changed since: the entry
//! fails as `target_changed`, says which file, and records the files as they are now, so a
//! person can look and retry.
//!
//! What cannot be pinned this way is said on the card instead: a whole folder or package
//! (`npm publish`, `cargo publish`, `docker push`, `terraform apply`), a name built at run
//! time, a pattern (`dist/*`).

use std::io::Read as _;
use std::path::Path;

use navak_outbox::{Arg, CommandWords, Verdict};

/// Largest file pinned; a larger one cannot be checked and counts as changed.
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// The first line of a recorded pin.
const VERSION: &str = "payload-pin 1";

/// What the card adds to the recipient of a command whose files are pinned.
const PINNED_NOTE: &str = "sends files, pinned when held:";

/// What the card adds when the content a command sends cannot be pinned.
pub(crate) const UNPINNABLE_NOTE: &str = "sends content Navak cannot pin (a folder, a package, a pattern or a name known only when it runs): check it by hand before approving";

/// The files the outward parts of `verdict` read their payload from, as written, and whether
/// some of what they send cannot be named.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Payload {
    pub(crate) files: Vec<String>,
    pub(crate) unpinnable: bool,
}

impl Payload {
    /// Whether the command sends nothing from the disk that the engine knows of.
    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && !self.unpinnable
    }
}

/// The payload of every outward part of `verdict`.
pub(crate) fn of(verdict: &Verdict) -> Payload {
    let mut payload = Payload::default();
    for part in verdict.parts.iter().filter(|p| p.class.is_outward()) {
        match &part.command {
            Some(command) => read_command(command, &mut payload),
            None => payload.unpinnable = true,
        }
    }
    payload.files.sort();
    payload.files.dedup();
    payload
}

/// The values of options named `names` (`-d x`, `-dx`, `--data x`, `--data=x`), compared
/// without case when `fold` (PowerShell's parameters).
fn values<'a>(args: &'a [Arg], names: &[&str], fold: bool) -> Vec<(&'a str, bool)> {
    let same = |a: &str, b: &str| {
        if fold {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let text = args[i].text.as_str();
        if text == "--" {
            break;
        }
        for name in names {
            if same(text, name) {
                if let Some(next) = args.get(i + 1) {
                    out.push((next.text.as_str(), next.dynamic));
                    i += 1;
                }
                break;
            }
            let long = name.starts_with("--");
            if long {
                if text.len() > name.len() + 1
                    && same(&text[..name.len()], name)
                    && text.as_bytes()[name.len()] == b'='
                {
                    out.push((&text[name.len() + 1..], args[i].dynamic));
                    break;
                }
            } else if name.len() == 2
                && text.len() > 2
                && !text.starts_with("--")
                && text.starts_with(name)
            {
                out.push((&text[2..], args[i].dynamic));
                break;
            }
        }
        i += 1;
    }
    out
}

/// The positional words of `command` after the first `skip` of them.
fn positionals_after(command: &CommandWords, skip: usize) -> Vec<(&str, bool)> {
    command
        .positionals
        .iter()
        .skip(skip)
        .filter_map(|&i| command.args.get(i))
        .map(|arg| (arg.text.as_str(), arg.dynamic))
        .collect()
}

fn sub(command: &CommandWords, n: usize) -> Option<&str> {
    command
        .positionals
        .get(n)
        .and_then(|&i| command.args.get(i))
        .map(|arg| arg.text.as_str())
}

fn read_command(command: &CommandWords, payload: &mut Payload) {
    let mut file = |text: &str, dynamic: bool| {
        if dynamic || text.contains(['*', '?']) {
            payload.unpinnable = true;
        } else if !text.is_empty() && text != "-" {
            payload.files.push(text.to_owned());
        }
    };
    let args = &command.args;
    match command.program.as_str() {
        "curl" => {
            for (value, dynamic) in values(
                args,
                &["-d", "--data", "--data-binary", "--data-ascii", "--json"],
                false,
            ) {
                if let Some(path) = value.strip_prefix('@') {
                    file(path, dynamic);
                }
            }
            for (value, dynamic) in values(args, &["--data-urlencode"], false) {
                // `name@file` or `@file`; `name=content` sends no file.
                if let Some((name, path)) = value.split_once('@')
                    && !name.contains('=')
                {
                    file(path, dynamic);
                }
            }
            for (value, dynamic) in values(args, &["-F", "--form"], false) {
                if let Some((_, rest)) = value.split_once('=')
                    && let Some(path) = rest.strip_prefix('@').or_else(|| rest.strip_prefix('<'))
                {
                    file(path.split(';').next().unwrap_or(path), dynamic);
                }
            }
            for (value, dynamic) in values(args, &["-T", "--upload-file", "-K", "--config"], false)
            {
                file(value, dynamic);
            }
        }
        "wget" => {
            for (value, dynamic) in values(
                args,
                &["--post-file", "--body-file", "-i", "--input-file"],
                false,
            ) {
                file(value, dynamic);
            }
        }
        "gh" => {
            let api = sub(command, 0) == Some("api");
            for (value, dynamic) in values(args, &["--body-file", "--notes-file", "--input"], false)
            {
                file(value, dynamic);
            }
            for (value, dynamic) in values(args, &["-F", "--field"], false) {
                match value.split_once('=') {
                    Some((_, rest)) => {
                        if let Some(path) = rest.strip_prefix('@') {
                            file(path, dynamic);
                        }
                    }
                    // `-F file` is `--body-file` outside `gh api`.
                    None if !api => file(value, dynamic),
                    None => {}
                }
            }
            if sub(command, 0) == Some("release")
                && matches!(sub(command, 1), Some("create" | "upload"))
            {
                // `release create|upload <tag> <files>...`; `file#label` names the file.
                for (value, dynamic) in positionals_after(command, 3) {
                    file(value.split('#').next().unwrap_or(value), dynamic);
                }
            }
        }
        "invoke-restmethod" | "irm" | "invoke-webrequest" | "iwr" => {
            for (value, dynamic) in values(args, &["-InFile"], true) {
                file(value, dynamic);
            }
        }
        "scp" | "rsync" => {
            for (value, dynamic) in positionals_after(command, 0) {
                if !value.contains(':') {
                    file(value, dynamic);
                }
            }
        }
        "kubectl" | "oc" => {
            for (value, dynamic) in values(args, &["-f", "--filename"], false) {
                file(value, dynamic);
            }
        }
        "twine" => {
            for (value, dynamic) in positionals_after(command, 1) {
                file(value, dynamic);
            }
        }
        // A whole folder, package or image: nothing one file could pin.
        "npm" | "pnpm" | "yarn" | "cargo" | "docker" | "podman" | "terraform" | "tofu" | "helm"
        | "vercel" | "netlify" | "firebase" | "fly" | "flyctl" | "wrangler" => {
            payload.unpinnable = true;
        }
        _ => {}
    }
}

/// The files of `payload` as they are now, from `cwd`, in the text an entry keeps.
pub(crate) fn pin(payload: &Payload, cwd: &Path) -> String {
    let mut lines = vec![VERSION.to_owned()];
    if payload.unpinnable {
        lines.push("unpinnable".to_owned());
    }
    for name in &payload.files {
        lines.push(format!("{}\t{name}", state_of(&cwd.join(name))));
    }
    lines.join("\n")
}

/// `missing`, `folder`, `unreadable` or the SHA-256 of the file.
fn state_of(path: &Path) -> String {
    use sha2::{Digest as _, Sha256};
    let Ok(meta) = std::fs::metadata(path) else {
        return "missing".to_owned();
    };
    if meta.is_dir() {
        return "folder".to_owned();
    }
    if meta.len() > MAX_FILE_BYTES {
        return "unreadable".to_owned();
    }
    let Ok(file) = std::fs::File::open(path) else {
        return "unreadable".to_owned();
    };
    let mut hasher = Sha256::new();
    let mut reader = file.take(MAX_FILE_BYTES + 1);
    let mut buffer = vec![0u8; 256 * 1024];
    let mut total: u64 = 0;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                hasher.update(&buffer[..n]);
            }
            Err(_) => return "unreadable".to_owned(),
        }
    }
    if total > MAX_FILE_BYTES {
        return "unreadable".to_owned();
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What the card adds to the recipient for `pin`; empty for a command that sends no file.
pub(crate) fn describe(pin: &str) -> String {
    let mut files = Vec::new();
    let mut unpinnable = false;
    for line in pin.lines().skip(1) {
        if line == "unpinnable" {
            unpinnable = true;
        } else if let Some((state, name)) = line.split_once('\t') {
            if matches!(state, "folder" | "unreadable") {
                unpinnable = true;
            }
            files.push(name);
        }
    }
    let mut parts = Vec::new();
    if !files.is_empty() {
        parts.push(format!("{PINNED_NOTE} {}", files.join(", ")));
    }
    if unpinnable {
        parts.push(UNPINNABLE_NOTE.to_owned());
    }
    parts.join("; ")
}

/// Why the files a command sends are not what was pinned when it was held, with the pin of
/// them as they are now; `Ok` when they are the same, or when the command sends none.
///
/// A file that was a folder or could not be read is not compared: the card said so. One
/// that cannot be read now counts as changed.
pub(crate) fn check(
    verdict: &Verdict,
    cwd: &Path,
    recorded: Option<&str>,
) -> Result<(), (String, String)> {
    let payload = of(verdict);
    if payload.files.is_empty() {
        return Ok(());
    }
    let now = pin(&payload, cwd);
    let Some(recorded) = recorded else {
        return Err((
            "Navak did not record the files this command sends when it was held. They are \
             recorded now: look at them, then retry if it should go."
                .to_owned(),
            now,
        ));
    };
    let was: std::collections::HashMap<&str, &str> = recorded
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once('\t'))
        .map(|(state, name)| (name, state))
        .collect();
    let mut changed = Vec::new();
    for line in now.lines().skip(1) {
        let Some((state, name)) = line.split_once('\t') else {
            continue;
        };
        let before = was.get(name).copied();
        let same = match before {
            Some("folder") => state == "folder",
            Some(before) => before == state && state != "unreadable",
            None => false,
        };
        if !same {
            changed.push(name.to_owned());
        }
    }
    if changed.is_empty() {
        return Ok(());
    }
    Err((
        format!(
            "Navak did not run this command: a file it sends changed after it was held ({}). \
             The files are recorded as they are now: look at them, then retry if it should go.",
            changed.join(", ")
        ),
        now,
    ))
}

#[cfg(test)]
mod tests {
    use navak_outbox::{RuleSet, Shell};

    use super::*;

    fn read(command: &str) -> Verdict {
        RuleSet::builtin().unwrap().classify(command, Shell::Posix)
    }

    #[test]
    fn the_files_a_held_command_sends_should_be_found_by_their_options() {
        for (command, files, unpinnable) in [
            (
                "gh pr create --title t --body-file notes.md",
                vec!["notes.md"],
                false,
            ),
            ("gh pr create -t t -F notes.md", vec!["notes.md"], false),
            (
                "curl -X POST -d @payload.json https://example.com",
                vec!["payload.json"],
                false,
            ),
            (
                "curl -F file=@report.pdf;type=application/pdf https://example.com",
                vec!["report.pdf"],
                false,
            ),
            ("npm publish", vec![], true),
            ("curl -X POST -d @\"$F\" https://example.com", vec![], true),
        ] {
            let payload = of(&read(command));
            assert_eq!(payload.files, files, "{command}");
            assert_eq!(payload.unpinnable, unpinnable, "{command}");
        }
    }

    #[test]
    fn a_file_changed_after_the_hold_should_stop_the_command() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.md"), "what the owner read").unwrap();
        let verdict = read("gh pr create --title t --body-file notes.md");
        let held = pin(&of(&verdict), dir.path());
        assert!(describe(&held).contains("notes.md"), "{}", describe(&held));
        assert_eq!(check(&verdict, dir.path(), Some(&held)), Ok(()));

        std::fs::write(dir.path().join("notes.md"), "something else").unwrap();

        let (why, now) = check(&verdict, dir.path(), Some(&held)).unwrap_err();
        assert!(why.contains("notes.md"), "{why}");
        assert_eq!(check(&verdict, dir.path(), Some(&now)), Ok(()));
    }
}

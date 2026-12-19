//! A child started through `navak_win::spawn` opens no console window, even
//! from a parent without a console (the engine, the window, a CI runner).
//!
//! The test binary plays three roles, chosen by `NAVAK_SPAWN_PROBE`: the test
//! starts itself without a console (`parent`), and that copy starts itself
//! again through the helper (`child`), which reports whether it can see a
//! console window.

#![cfg(windows)]
#![expect(
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use std::os::windows::process::CommandExt as _;
use std::process::{Command, Stdio};

use windows_sys::Win32::System::Console::GetConsoleWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;

const ROLE: &str = "NAVAK_SPAWN_PROBE";
const TEST: &str = "a_child_of_a_parent_without_a_console_should_get_no_console_window";
/// No console for the parent: like the engine started in the background.
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// `test` as the harness names it: prefixed with this file's module in the merged test binary,
/// so `--exact` finds it.
fn harness_name(test: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{test}"),
        None => test.to_owned(),
    }
}

fn run_role(command: &mut Command, role: &str) -> String {
    let output = command
        .args([
            &harness_name(TEST),
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(ROLE, role)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .expect("start the probe");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        // libtest may print the probe in the middle of its own line.
        .filter_map(|line| line.find("PROBE ").map(|at| line[at..].to_owned()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_child_of_a_parent_without_a_console_should_get_no_console_window() {
    let exe = std::env::current_exe().expect("test binary");
    match std::env::var(ROLE).as_deref() {
        Ok("child") => {
            // SAFETY: no preconditions; returns null without a console window.
            let window = unsafe { GetConsoleWindow() };
            // SAFETY: `IsWindowVisible` accepts any handle, null included.
            let visible = !window.is_null() && unsafe { IsWindowVisible(window) } != 0;
            println!("PROBE visible={visible}");
        }
        Ok("parent") => {
            let report = run_role(&mut navak_win::spawn::command(&exe), "child");
            println!("{report}");
        }
        _ => {
            // The parent itself has no console; only its own job is to start the child.
            // Deliberately around the helper: this parent must have no console at all.
            let mut parent = Command::new(&exe);
            parent.creation_flags(DETACHED_PROCESS);
            let report = run_role(&mut parent, "parent");
            assert_eq!(
                report, "PROBE visible=false",
                "a child started through the helper showed a console window"
            );
        }
    }
}

/// Every child process of Navak's crates goes through `navak_win::spawn`: a
/// `Command::new` or a `creation_flags` without `no_window_flags` elsewhere
/// would flash a console window. `navak-app` is checked by its own crate.
#[test]
fn no_crate_should_start_a_process_around_the_helper() {
    // The helper itself, and the test parent that must have no console at all.
    const ALLOWED: [&str; 2] = ["navak-win/src/spawn.rs", "navak-win/tests/it/spawn.rs"];
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut found = Vec::new();
    let mut stack = vec![crates.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read the crates") {
            let path = entry.expect("entry").path();
            let relative = path
                .strip_prefix(&crates)
                .expect("below the crates")
                .to_string_lossy()
                .replace('\\', "/");
            if relative.starts_with("navak-app") || relative.contains("target") {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if relative.ends_with(".rs") && !ALLOWED.contains(&relative.as_str()) {
                let text = std::fs::read_to_string(&path).expect("read a source file");
                let wanted = CONSOLE_WANTED
                    .iter()
                    .find(|(file, _)| *file == relative)
                    .map_or(0, |(_, count)| *count);
                let count = bypasses(&text);
                if count != wanted {
                    found.push(format!("{relative}: {count} (allowed {wanted})"));
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "processes started around navak_win::spawn:\n{}",
        found.join("\n")
    );
}

/// Places that start a process with a console on purpose, and how many.
const CONSOLE_WANTED: [(&str, usize); 2] = [
    // `navak engine start --foreground` runs the engine in the caller's
    // console so that Ctrl+C there reaches the engine.
    ("navak-cli/src/engine_ctl.rs", 1),
    // The release key tool is run by hand from a terminal, never by Navak:
    // its `whoami` and `icacls` share that terminal, so no window can flash,
    // and `icacls` must be able to print its errors there. The third start
    // is the tool's own test reading the key file's access list.
    ("navak-update/examples/release_key/main.rs", 3),
];

/// How many process starts in `source` go around the helper: a process
/// command built directly (however the call is wrapped over lines), a
/// process command imported under another name, or creation flags set
/// without `no_window_flags`. Only the word `Command` counts, so a type
/// that merely ends in it (a bot's `BotCommand`) is not a process. Comments
/// are not code.
fn bypasses(source: &str) -> usize {
    // A crate or module compiled exclusively outside Windows cannot open a Windows
    // console. An attribute on an individual item does not exclude the file.
    let first = source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("//"));
    if first.is_some_and(|line| {
        matches!(
            compact(line).as_str(),
            r#"#![cfg(target_os="linux")]"# | "#![cfg(not(windows))]"
        )
    }) {
        return 0;
    }
    let lines: Vec<&str> = source
        .lines()
        .map(|line| line.find("//").map_or(line, |at| &line[..at]))
        .collect();
    let code = compact(&lines.join("\n"));
    // An alias hides the type from the search below, so it is not allowed at all.
    let aliases = word_matches(&code, "Command as ");
    let built = word_matches(&code, "Command::new(");
    let flags = code
        .match_indices("creation_flags(")
        .filter(|(at, _)| {
            let call = &code[*at..];
            let end = call.find(')').unwrap_or(call.len());
            !call[..end].contains("no_window_flags(")
        })
        .count();
    aliases + built + flags
}

/// `source` without whitespace, except one space between two word
/// characters: `std::process::Command\n    ::new(` reads as one call, and
/// `return Command::new(` keeps `Command` a word of its own.
fn compact(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut gap = false;
    for c in source.chars() {
        if c.is_whitespace() {
            gap = true;
            continue;
        }
        if gap && is_word(c) && out.chars().next_back().is_some_and(is_word) {
            out.push(' ');
        }
        gap = false;
        out.push(c);
    }
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Matches of `needle` in `code` that start a word.
fn word_matches(code: &str, needle: &str) -> usize {
    code.match_indices(needle)
        .filter(|(at, _)| !code[..*at].chars().next_back().is_some_and(is_word))
        .count()
}

#[test]
fn the_guard_should_tell_a_process_from_a_word_ending_in_command() {
    let samples = [
        ("BotCommand::new(\"sessions\", \"List sessions\")", 0),
        ("let commands: Vec<BotCommand> = Vec::new();", 0),
        ("use teloxide::types::BotCommand as Entry;", 0),
        ("let c = SlashCommand\n    ::new(\"help\");", 0),
        ("return Command::new(\"git\");", 1),
        ("return\n    Command::new(\"git\");", 1),
        ("tokio::process::Command::new(\"git\")", 1),
        ("let c = std::process::Command::new(\"git\");", 1),
        ("use std::process::{Command as Run, Stdio};", 1),
    ];
    for (source, wanted) in samples {
        assert_eq!(bypasses(source), wanted, "{source}");
    }
}

#[test]
fn only_a_non_windows_inner_attribute_excludes_the_whole_source() {
    let command = "Command::new(\"git\")";
    let header = r#"#![cfg(target_os = "linux")]"#;
    assert_eq!(bypasses(&format!("#![cfg(not(windows))]\n{command}")), 0);
    assert_eq!(
        bypasses(&format!("#[cfg(not(windows))]\nfn one() {{}}\n{command}")),
        1
    );
    assert_eq!(
        bypasses(&format!("//! Linux process tests\n\n{header}\n{command}")),
        0
    );
    assert_eq!(
        bypasses(&format!(
            "#[cfg(target_os = \"linux\")]\nfn one() {{}}\n{command}"
        )),
        1
    );
    assert_eq!(
        bypasses(&format!("mod nested {{\n{header}\n}}\n{command}")),
        1
    );
    assert_eq!(bypasses(&format!("// {header}\n{command}")), 1);
    assert_eq!(
        bypasses(&format!("#![cfg(any(windows, unix))]\n{command}")),
        1
    );
}

#[test]
fn the_guard_should_find_every_way_around_the_helper() {
    let direct = "let child = Command::new(\"git\").spawn();";
    let wrapped = "let child = std::process::Command\n    ::new(\"git\")\n    .spawn();";
    let aliased = "use std::process::Command as Spawn;\nlet child = Spawn::new(\"git\");";
    let aliased_in_braces = "use tokio::process::{\n    Command as Spawn,\n};";
    let bare_flags =
        "navak_win::spawn::command(\"git\")\n    .creation_flags(\n        0x8,\n    );";
    let helper = "let child = navak_win::spawn::command(\"git\")\n    .creation_flags(navak_win::spawn::no_window_flags(\n        CREATE_SUSPENDED,\n    ));";
    let in_a_comment = "// Command::new(\"git\") would flash a window";

    assert_eq!(
        [
            direct,
            wrapped,
            aliased,
            aliased_in_braces,
            bare_flags,
            helper,
            in_a_comment
        ]
        .map(bypasses),
        [1, 1, 1, 1, 1, 0, 0],
        "the guard missed a process started around the helper"
    );
}

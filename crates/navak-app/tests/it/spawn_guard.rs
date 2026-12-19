//! Every child process of the window, its tools and its tests goes through
//! `navak_win::spawn`: a `Command::new` or a `creation_flags` without
//! `no_window_flags` would flash a console window on the user's screen.
//! The other crates are checked by `navak-win`'s own test.

#![allow(clippy::expect_used, reason = "a test fails by panicking")]

#[test]
fn the_window_starts_no_process_around_the_helper() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let this = std::path::Path::new(file!())
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read the crate") {
            let path = entry.expect("entry").path();
            let relative = path
                .strip_prefix(root)
                .expect("below the crate")
                .to_string_lossy()
                .replace('\\', "/");
            if relative.starts_with("target") {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if relative.ends_with(".rs") && relative != format!("tests/it/{this}") {
                let text = std::fs::read_to_string(&path).expect("read a source file");
                for (n, line) in text.lines().enumerate() {
                    let bypass = line.contains("Command::new(")
                        || (line.contains("creation_flags(") && !line.contains("no_window_flags("));
                    if bypass && !line.trim_start().starts_with("//") {
                        found.push(format!("{relative}:{}: {}", n + 1, line.trim()));
                    }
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

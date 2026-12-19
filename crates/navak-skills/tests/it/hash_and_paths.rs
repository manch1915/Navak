//! Content hash against the published vectors of the `skills` lock file, and the path
//! rules that keep files inside their folder.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use navak_skills::hash::{content_hash, hash_dir, is_excluded};
use navak_skills::paths::{check_component, check_relative_path, join_checked};
use navak_skills::{Error, ReadLimits};

const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const ONE: &str = "93c36952d8843b33e68ae970ebabcc03e1687c9bb0dd1ecaf357060318952f55";
const TWO: &str = "b22c4d22aa319d2924312fa18fcbfedc88fa89c74dbd8f298c683e1caf7b7f24";

#[test]
fn published_vectors() {
    assert_eq!(content_hash(std::iter::empty()), EMPTY);
    assert_eq!(content_hash([("SKILL.md", b"# hi\n".as_slice())]), ONE);
    assert_eq!(
        content_hash([
            ("docs/b.md", b"b\n".as_slice()),
            ("SKILL.md", b"a\n".as_slice())
        ]),
        TWO
    );
}

#[test]
fn crlf_exclusions_and_binary() {
    // CRLF in text counts as LF.
    assert_eq!(content_hash([("SKILL.md", b"# hi\r\n".as_slice())]), ONE);
    // metadata.json and the excluded folders do not count.
    assert_eq!(
        content_hash([
            ("SKILL.md", b"# hi\n".as_slice()),
            ("metadata.json", b"{}".as_slice()),
            ("sub/metadata.json", b"{}".as_slice()),
            (".git/config", b"x".as_slice()),
            ("a/__pycache__/m.pyc", b"x".as_slice()),
        ]),
        ONE
    );
    assert!(is_excluded("x/__pypackages__/y"));
    assert!(!is_excluded("metadata.json.bak"));
    // A file with a NUL byte keeps its CRLF.
    let bin_crlf = content_hash([("a.bin", b"\0\r\n".as_slice())]);
    let bin_lf = content_hash([("a.bin", b"\0\n".as_slice())]);
    assert_ne!(bin_crlf, bin_lf);
}

#[test]
fn hash_dir_matches_vectors() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("skill");
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::write(dir.join("SKILL.md"), "a\r\n").unwrap();
    std::fs::write(dir.join("docs").join("b.md"), "b\n").unwrap();
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join(".git").join("HEAD"), "x").unwrap();
    assert_eq!(hash_dir(&dir, &ReadLimits::default()).unwrap(), TWO);
}

#[test]
fn hash_dir_refuses_past_limits() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("SKILL.md"), vec![b'a'; 100]).unwrap();
    let limits = ReadLimits {
        max_file_bytes: 10,
        ..ReadLimits::default()
    };
    assert!(matches!(
        hash_dir(tmp.path(), &limits),
        Err(Error::Limit(_))
    ));
}

#[test]
fn unsafe_relative_paths_are_refused() {
    for bad in [
        "",
        "../x",
        "a/../../x",
        "a/./b",
        "/etc/passwd",
        "C:/Windows/x",
        "C:x",
        "\\\\server\\share\\x",
        "a\\b",
        "a//b",
        "a/",
        "file.txt:stream",
        "a/b:$DATA",
        "CON",
        "nul.txt",
        "dir/com1.md",
        "LPT9",
        "com¹",
        "conout$",
        "name.",
        "name ",
        "a/b. /c",
        "x<y",
        "a|b",
        "q?",
        "star*",
        "tab\there",
    ] {
        assert!(
            matches!(check_relative_path(bad), Err(Error::UnsafePath { .. })),
            "{bad:?} should be refused"
        );
    }
    let deep = vec!["d"; 40].join("/");
    assert!(check_relative_path(&deep).is_err());
}

#[test]
fn safe_relative_paths_pass() {
    for good in [
        "SKILL.md",
        "scripts/run.sh",
        "docs/Руководство.md",
        "a b/c d.txt",
        ".claude-plugin/plugin.json",
        "console.md",
        "com10.txt",
        "auxiliary/x",
    ] {
        assert!(check_relative_path(good).is_ok(), "{good:?} should pass");
    }
    assert!(check_component("..").is_err());
    let root = std::path::Path::new("root");
    assert_eq!(
        join_checked(root, "a/b.md").unwrap(),
        root.join("a").join("b.md")
    );
    assert!(join_checked(root, "../b.md").is_err());
}

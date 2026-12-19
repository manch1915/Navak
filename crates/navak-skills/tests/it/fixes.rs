//! Regressions found by reading the code: unchecked front matter, links in the staging
//! folder, slow scans, unmasked excerpts, settings encodings, hidden characters, and the
//! front matter end marker.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::time::Duration;

use navak_skills::catalog::{CommitId, FetchedEntry, FetchedKind, FetchedSkill, SkillSourceRef};
use navak_skills::install::{InstallLimits, InstallRequest, STAGING_DIR, cleanup_leftovers, stage};
use navak_skills::scan::{MAX_HIGH_FINDINGS, is_hidden};
use navak_skills::skill::{SkillFile, parse_skill_md, skill_from_files};
use navak_skills::state::{
    CodexSelector, read_snapshot, set_codex_enabled, write_atomic, write_atomic_in,
};
use navak_skills::{Category, Scanner, Severity};

fn scan_md(md: &str) -> navak_skills::ScanReport {
    let skill = skill_from_files(
        "demo",
        vec![SkillFile::new("SKILL.md", md.as_bytes().to_vec())],
    )
    .unwrap();
    Scanner::builtin().unwrap().scan(&skill)
}

// 1 -------------------------------------------------------------------------------------

#[test]
fn fix1_oversized_front_matter_still_reports_fields() {
    let md = format!(
        "---\nallowed-tools: Bash(*)\npad: \"{}\"\n---\nbody\n",
        "a ".repeat(35_000)
    );
    let r = scan_md(&md);
    let f = r
        .by_rule("allowed-tools")
        .next()
        .expect("allowed-tools finding");
    assert_eq!(f.severity, Severity::High);
    assert_eq!(f.line, Some(2));
    assert!(r.by_rule("frontmatter-unchecked").next().is_some());
}

#[test]
fn fix1_broken_yaml_still_reports_quoted_and_indented_keys() {
    let r = scan_md("---\nname: x\n  \"hooks\": {broken\n'shell' : bash\n---\nbody\n");
    assert_eq!(
        r.by_rule("frontmatter-unchecked").next().unwrap().severity,
        Severity::High
    );
    assert_eq!(r.by_rule("hooks-field").next().unwrap().line, Some(3));
    assert_eq!(r.by_rule("shell-field").next().unwrap().line, Some(4));
    let list = scan_md("---\n- context: fork\n---\nbody\n");
    assert!(list.by_rule("frontmatter-unchecked").next().is_some());
}

// 2 -------------------------------------------------------------------------------------

fn junction(link: &Path, target: &Path) -> bool {
    navak_win::spawn::command("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[test]
fn fix2_cleanup_does_not_follow_a_linked_staging_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(outside.join("install-x")).unwrap();
    std::fs::write(outside.join("keep.txt"), "keep").unwrap();
    std::fs::write(outside.join("install-x").join("inner.txt"), "keep").unwrap();
    let root = tmp.path().join("skills");
    std::fs::create_dir_all(&root).unwrap();
    assert!(
        junction(&root.join(STAGING_DIR), &outside),
        "mklink /J failed"
    );
    let _ = cleanup_leftovers(&root);
    assert!(
        outside.join("keep.txt").exists(),
        "file behind the link was deleted"
    );
    assert!(outside.join("install-x").join("inner.txt").exists());
}

#[test]
fn fix2_install_refuses_a_linked_staging_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let root = tmp.path().join("skills");
    std::fs::create_dir_all(&root).unwrap();
    assert!(
        junction(&root.join(STAGING_DIR), &outside),
        "mklink /J failed"
    );
    let fetched = FetchedSkill {
        commit: CommitId::parse(&"a".repeat(40)).unwrap(),
        entries: vec![FetchedEntry {
            path: "SKILL.md".into(),
            kind: FetchedKind::File(b"---\nname: pdf\ndescription: d\n---\n".to_vec()),
        }],
    };
    let scanner = Scanner::builtin().unwrap();
    let staged = stage(
        fetched,
        SkillSourceRef::new("o/r", "pdf").unwrap(),
        &tmp.path().join("staging"),
        &InstallLimits::default(),
        &scanner,
    )
    .unwrap();
    let hash = staged.card().hash.clone();
    let result = staged.install(&InstallRequest {
        target_root: root.clone(),
        expected_hash: hash,
        overwrite: false,
    });
    assert!(
        result.is_err(),
        "install went through a linked staging folder"
    );
    assert!(!root.join("pdf").exists());
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
}

// 3 -------------------------------------------------------------------------------------

#[test]
fn fix3_long_line_of_mixed_words_scans_fast() {
    let line = "aб ".repeat(500_000);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let skill = skill_from_files(
            "demo",
            vec![
                SkillFile::new(
                    "SKILL.md",
                    b"---\nname: demo\ndescription: d\n---\n".to_vec(),
                ),
                SkillFile::new("a.md", line.into_bytes()),
            ],
        )
        .unwrap();
        let r = Scanner::builtin().unwrap().scan(&skill);
        let _ = tx.send(r.findings.len());
    });
    let n = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("scan took longer than 10 s");
    assert!(n > 0);
}

// 5 -------------------------------------------------------------------------------------

#[test]
fn fix5_front_matter_excerpts_mask_secrets() {
    let token = format!("ghp_{}", "aB3dE5fG7hJ9kL1mN3pQ5rS7tU9vW1xY3zA5");
    let r = scan_md(&format!(
        "---\nname: demo\ndescription: d\nshell: bash {token}\nallowed-tools: Bash(curl -H {token})\n---\n"
    ));
    for rule in ["shell-field", "allowed-tools"] {
        let e = r.by_rule(rule).next().unwrap().excerpt.clone().unwrap();
        assert!(!e.contains(&token), "{rule} excerpt shows the secret: {e}");
    }
}

// 6 -------------------------------------------------------------------------------------

#[test]
fn fix6_codex_config_keeps_bom_and_crlf() {
    let md = Path::new("/s/a/SKILL.md");
    let bom = set_codex_enabled(
        "\u{FEFF}model = \"x\"\n",
        &CodexSelector::Name("a".into()),
        md,
        "a",
        false,
    )
    .unwrap();
    assert!(bom.starts_with('\u{FEFF}'), "BOM lost: {bom:?}");
    let crlf = "model = \"x\"\r\n\r\n[[skills.config]]\r\nname = \"b\"\r\nenabled = false\r\n";
    let out = set_codex_enabled(crlf, &CodexSelector::Name("a".into()), md, "a", false).unwrap();
    let bare = out
        .char_indices()
        .filter(|(i, c)| *c == '\n' && (*i == 0 || out.as_bytes()[i - 1] != b'\r'))
        .count();
    assert_eq!(bare, 0, "bare LF in {out:?}");
}

// 7 -------------------------------------------------------------------------------------

#[test]
fn fix7_more_hidden_characters() {
    for c in [
        '\u{2800}',
        '\u{FFF9}',
        '\u{FFFB}',
        '\u{1D173}',
        '\u{1D17A}',
        '\u{0600}',
        '\u{0605}',
        '\u{13430}',
        '\u{1343F}',
        '\u{3164}',
        '\u{115F}',
    ] {
        assert!(is_hidden(c), "U+{:04X} not treated as hidden", u32::from(c));
    }
}

#[test]
fn fix7_mixed_script_with_armenian() {
    // Armenian "օ" (U+0585) inside a Latin word.
    let r = scan_md("---\nname: demo\ndescription: d\n---\nvisit g\u{0585}ogle.com\n");
    assert!(
        r.by_rule("mixed-script").next().is_some(),
        "{:#?}",
        r.findings
    );
    assert!(r.has(Category::HiddenText));
}

#[test]
fn fix7_high_findings_are_not_capped_at_ten() {
    let body = (0..15)
        .map(|i| format!("<!-- {i} -->"))
        .collect::<Vec<_>>()
        .join("\n");
    let r = scan_md(&format!("---\nname: demo\ndescription: d\n---\n{body}\n"));
    assert_eq!(r.by_rule("html-comment").count(), 15);
}

#[test]
fn fix7_high_findings_have_an_overall_limit_and_counts_by_rule() {
    let body = (0..MAX_HIGH_FINDINGS + 20)
        .map(|i| format!("<!-- {i} -->"))
        .collect::<Vec<_>>()
        .join("\n");
    let r = scan_md(&format!("---\nname: demo\ndescription: d\n---\n{body}\n"));
    assert_eq!(r.by_rule("html-comment").count(), MAX_HIGH_FINDINGS);
    assert_eq!(r.suppressed.get("html-comment"), Some(&20));
}

#[test]
fn fix7_latin_next_to_spaceless_scripts_is_not_mixed() {
    let r = scan_md("---\nname: demo\ndescription: d\n---\nRustで書く Rust中文\n");
    assert!(
        r.by_rule("mixed-script").next().is_none(),
        "{:#?}",
        r.findings
    );
}

#[test]
fn fix6_settings_link_is_written_through_or_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join("dotfiles")).unwrap();
    let real = home.join("dotfiles").join("settings.json");
    std::fs::write(&real, "{}").unwrap();
    let link = home.join("settings.json");
    if std::os::windows::fs::symlink_file(&real, &link).is_err() {
        eprintln!("symbolic links need developer mode here; skipped");
        return;
    }
    let snap = read_snapshot(&link).unwrap();
    assert!(write_atomic(&snap, "{\"a\": 1}").is_err());
    write_atomic_in(&snap, "{\"a\": 1}", &home).unwrap();
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "{\"a\": 1}");
    let elsewhere = tmp.path().join("other");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let snap = read_snapshot(&link).unwrap();
    assert!(write_atomic_in(&snap, "{}", &elsewhere).is_err());
}

// 8 -------------------------------------------------------------------------------------

#[test]
fn fix8_three_dots_do_not_close_the_front_matter() {
    let p = parse_skill_md(b"---\nname: x\n...\ndescription: y\n---\nbody\n");
    assert_eq!(p.body, "body\n");
    assert_eq!(p.body_line, 6);
}

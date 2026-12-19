//! The notes folder on temporary folders: walking, searching, editing and drafts.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use navak_notes::instructions::Agent;
use navak_notes::memory::{
    AgentMemoryKind, Draft, MemoryDir, NoteSearch, NoteUpdate, ScanLimits, SimpleSearch,
    SkipReason, agent_memory_files, read_agent_memory_file,
};
use navak_notes::{Error, NoFilter, Value};
use navak_redact::{KnownSecrets, Lang, Redactor, Rules};

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn notes_dir() -> (tempfile::TempDir, MemoryDir) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("notes");
    fs::create_dir_all(&root).unwrap();
    let dir = MemoryDir::open(&root).unwrap();
    (tmp, dir)
}

const NOTE_WITH_UNKNOWN_FIELDS: &str = "---\ntitle: Caddy\ntype: note\nowner_field: { keep: me }\n# a comment the owner wrote\ntags:\n  - infra\npermalink: infra/caddy\naliases: [\"веб-сервер\", caddy2]\n---\n\n# Caddy\n\n- [fact] reload is safe #ops\n";

#[test]
fn editing_a_note_keeps_fields_the_crate_does_not_know() {
    let (_tmp, dir) = notes_dir();
    write(&dir.root().join("infra/caddy.md"), NOTE_WITH_UNKNOWN_FIELDS);
    let note = dir.read("infra/caddy.md").unwrap();
    assert_eq!(note.permalink.as_deref(), Some("infra/caddy"));

    let change = NoteUpdate {
        title: Some("Caddy: reverse proxy".into()),
        tags: None,
        body: Some("\n# Caddy\n\n- [fact] reload is safe #ops\n- [fact] config in /etc\n".into()),
    };
    let saved = dir
        .update("infra/caddy.md", &change, &note.doc.fingerprint, &NoFilter)
        .unwrap();
    let on_disk = fs::read_to_string(dir.root().join("infra/caddy.md")).unwrap();
    assert_eq!(
        on_disk,
        "---\ntitle: \"Caddy: reverse proxy\"\ntype: note\nowner_field: { keep: me }\n# a comment the owner wrote\ntags:\n  - infra\npermalink: infra/caddy\naliases: [\"веб-сервер\", caddy2]\n---\n\n# Caddy\n\n- [fact] reload is safe #ops\n- [fact] config in /etc\n"
    );
    assert_eq!(saved.title, "Caddy: reverse proxy");
    assert_eq!(saved.observations.len(), 2);
    let front = saved.front.unwrap();
    assert_eq!(
        front.get("aliases"),
        Some(&Value::List(vec!["веб-сервер".into(), "caddy2".into()]))
    );

    // Changing only the body leaves the front matter byte for byte.
    let again = dir
        .update(
            "infra/caddy.md",
            &NoteUpdate {
                body: Some("\nshort\n".into()),
                ..NoteUpdate::default()
            },
            &saved.doc.fingerprint,
            &NoFilter,
        )
        .unwrap();
    assert!(
        again
            .doc
            .text
            .starts_with(&on_disk[..on_disk.find("\n---\n").unwrap() + 5])
    );
}

#[test]
fn a_note_changed_on_disk_is_not_overwritten() {
    let (_tmp, dir) = notes_dir();
    write(&dir.root().join("a.md"), "# A\n");
    let note = dir.read("a.md").unwrap();
    // The Basic Memory indexer adds a permalink after we read.
    write(&dir.root().join("a.md"), "---\npermalink: a\n---\n# A\n");
    let err = dir
        .save_text(
            "a.md",
            "# A edited\n",
            Some(&note.doc.fingerprint),
            &NoFilter,
        )
        .unwrap_err();
    assert!(matches!(err, Error::Conflict(_)), "{err:?}");
    let err = dir
        .update(
            "a.md",
            &NoteUpdate::default(),
            &note.doc.fingerprint,
            &NoFilter,
        )
        .unwrap_err();
    assert!(matches!(err, Error::Conflict(_)), "{err:?}");
    assert_eq!(
        fs::read_to_string(dir.root().join("a.md")).unwrap(),
        "---\npermalink: a\n---\n# A\n"
    );
    // Creating over an existing note is refused too.
    let err = dir.save_text("a.md", "x", None, &NoFilter).unwrap_err();
    assert!(matches!(err, Error::Conflict(_)), "{err:?}");
}

#[test]
fn crlf_and_bom_survive_an_update() {
    let (_tmp, dir) = notes_dir();
    fs::write(
        dir.root().join("w.md"),
        b"\xEF\xBB\xBF---\r\ntitle: W\r\nx-custom: 1\r\n---\r\nbody\r\n",
    )
    .unwrap();
    let note = dir.read("w.md").unwrap();
    dir.update(
        "w.md",
        &NoteUpdate {
            tags: Some(vec!["a b".into(), "c".into()]),
            ..NoteUpdate::default()
        },
        &note.doc.fingerprint,
        &NoFilter,
    )
    .unwrap();
    assert_eq!(
        fs::read(dir.root().join("w.md")).unwrap(),
        b"\xEF\xBB\xBF---\r\ntitle: W\r\nx-custom: 1\r\ntags:\r\n- a b\r\n- c\r\n---\r\nbody\r\n"
    );
}

#[test]
fn note_paths_cannot_leave_the_folder() {
    let (tmp, dir) = notes_dir();
    write(&tmp.path().join("secret.md"), "outside");
    for rel in [
        "../secret.md",
        "a/../../secret.md",
        "..\\secret.md",
        "/etc/x.md",
        "C:/x.md",
        "C:x.md",
        "note.md:stream",
        "CON.md",
        "sub/nul.md",
        ".hidden.md",
        "note.txt",
        "dots. /x.md",
        "",
    ] {
        let err = dir.note_path(rel).unwrap_err();
        assert!(
            matches!(err, Error::PathNotAllowed { .. }),
            "{rel}: {err:?}"
        );
        assert!(dir.save_text(rel, "x", None, &NoFilter).is_err(), "{rel}");
    }
    assert_eq!(
        fs::read_to_string(tmp.path().join("secret.md")).unwrap(),
        "outside"
    );
    assert!(dir.note_path("Проекты/заметка.md").is_ok());
}

#[test]
fn drafts_stay_in_memory_until_committed_and_get_safe_names() {
    let (_tmp, dir) = notes_dir();
    let draft = Draft::capture(
        "Restart with `caddy reload`.",
        Some("navak://session/42".into()),
        Some("CON".into()),
        Some("inbox".into()),
    );
    // Nothing on disk yet.
    assert!(fs::read_dir(dir.root()).unwrap().next().is_none());

    let first = dir.commit_draft(&draft, &NoFilter).unwrap();
    assert_eq!(first.rel_path, "inbox/CON_.md");
    assert_eq!(first.title, "CON");
    let front = first.front.as_ref().unwrap();
    assert_eq!(
        front.get("source"),
        Some(&Value::Str("navak://session/42".into()))
    );
    assert!(first.body().contains("## Observations\n\n## Relations\n"));

    let second = dir.commit_draft(&draft, &NoFilter).unwrap();
    assert_eq!(second.rel_path, "inbox/CON_ 2.md");
    assert_eq!(
        fs::read_to_string(dir.root().join("inbox/CON_.md")).unwrap(),
        first.doc.text
    );

    let odd = Draft::capture("x", None, Some("a/b: c? *d*. ".into()), None);
    assert_eq!(
        dir.commit_draft(&odd, &NoFilter).unwrap().rel_path,
        "a b c d.md"
    );
    let ru = Draft::capture(
        "Перезапуск Caddy\nтекст",
        None,
        None,
        Some("заметки".into()),
    );
    assert_eq!(
        dir.commit_draft(&ru, &NoFilter).unwrap().rel_path,
        "заметки/Перезапуск Caddy.md"
    );
    assert!(
        dir.commit_draft(
            &Draft::capture("x", None, None, Some("../up".into())),
            &NoFilter
        )
        .is_err()
    );
}

#[test]
fn secrets_are_masked_before_they_reach_the_disk() {
    let (_tmp, dir) = notes_dir();
    let secret = "zq8-very-secret-value-0042";
    let redactor = Redactor::new(
        Rules::builtin().unwrap(),
        KnownSecrets::from_values([secret]),
        Lang::En,
    );
    let draft = Draft::capture(
        format!("token is {secret} here"),
        None,
        Some("Token".into()),
        None,
    );
    let note = dir.commit_draft(&draft, &redactor).unwrap();
    let on_disk = fs::read_to_string(dir.root().join(&note.rel_path)).unwrap();
    assert!(!on_disk.contains(secret));
    assert!(on_disk.contains("token is ‹secret: known-secret› here"));

    let saved = dir
        .save_text(
            "plain.md",
            &format!("---\ntitle: P\n---\nkey {secret}\n"),
            None,
            &redactor,
        )
        .unwrap();
    assert!(!saved.doc.text.contains(secret));
    let updated = dir
        .update(
            "plain.md",
            &NoteUpdate {
                title: Some(format!("about {secret}")),
                ..NoteUpdate::default()
            },
            &saved.doc.fingerprint,
            &redactor,
        )
        .unwrap();
    assert!(!fs::read_to_string(updated.path()).unwrap().contains(secret));
    assert_eq!(updated.title, "about ‹secret: known-secret›");
}

#[test]
fn scan_skips_hidden_and_service_folders_and_honours_limits() {
    let (_tmp, dir) = notes_dir();
    let root = dir.root().to_owned();
    write(&root.join("a.md"), "# A\nalpha");
    write(&root.join("b.md"), "# B");
    write(&root.join("deep/c.md"), "# C");
    write(&root.join("deep/er/d.md"), "# D");
    write(&root.join(".obsidian/x.md"), "# hidden");
    write(&root.join(".git/y.md"), "# hidden");
    write(&root.join("node_modules/z.md"), "# service");
    write(&root.join("big.md"), &"x".repeat(5_000));
    write(&root.join("not-a-note.txt"), "text");
    fs::write(root.join("bad.md"), [0xC3, 0x28]).unwrap();

    let limits = ScanLimits {
        max_files: 100,
        max_file_bytes: 1_000,
        max_depth: 1,
        ..ScanLimits::default()
    };
    let scan = dir.scan(&limits);
    let paths: Vec<&str> = scan.notes.iter().map(|n| n.rel_path.as_str()).collect();
    assert_eq!(paths, vec!["a.md", "b.md", "deep/c.md"]);
    assert!(scan.limited, "deep/er is below the depth limit");
    let skipped: Vec<(&str, &SkipReason)> = scan
        .skipped
        .iter()
        .map(|s| (s.rel_path.as_str(), &s.reason))
        .collect();
    assert_eq!(
        skipped,
        vec![
            ("bad.md", &SkipReason::NotUtf8),
            ("big.md", &SkipReason::TooLarge(5_000))
        ]
    );

    let few = dir.scan(&ScanLimits {
        max_files: 2,
        ..ScanLimits::default()
    });
    assert_eq!(few.notes.len(), 2);
    assert!(few.limited);

    let note = &scan.notes[0];
    assert_eq!(note.title, "A");
    assert!(note.index_text().contains("alpha"));
    assert!(note.modified.is_some());
}

#[test]
fn simple_search_ranks_title_matches_first() {
    let (_tmp, dir) = notes_dir();
    let root = dir.root().to_owned();
    write(
        &root.join("caddy.md"),
        "---\ntitle: Caddy reload\ntags: [infra]\n---\nHow to reload.",
    );
    write(
        &root.join("docker.md"),
        "# Docker\nAfter a change, caddy needs a reload too.",
    );
    write(&root.join("other.md"), "# Other\nNothing here about it.");
    write(
        &root.join("ru.md"),
        "# Перезапуск\nЗаметки про Caddy и перезапуск сервера.",
    );
    let notes = dir.scan(&ScanLimits::default()).notes;
    let search = SimpleSearch::new(&notes);

    let hits = search.search("caddy reload", 10);
    let order: Vec<&str> = hits.iter().map(|h| h.rel_path.as_str()).collect();
    assert_eq!(order, vec!["caddy.md", "docker.md"]);
    assert_eq!(hits[1].snippet, "After a change, caddy needs a reload too.");

    let hits = search.search("ПЕРЕЗАПУСК", 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Перезапуск");
    assert!(
        search
            .search("infra", 10)
            .iter()
            .any(|h| h.rel_path == "caddy.md")
    );
    assert!(search.search("  ", 10).is_empty());
    assert_eq!(search.search("caddy", 1).len(), 1);
}

#[test]
fn agent_memory_is_listed_and_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let claude = tmp.path().join("claude-memory");
    let codex = tmp.path().join("codex-home");
    write(&claude.join("topic.md"), "topic");
    write(&claude.join("MEMORY.md"), "- [topic](topic.md)");
    write(&claude.join("notes.txt"), "not markdown");
    write(&codex.join("memories_v2/summary.md"), "summary");
    write(&codex.join("memories/old.json"), "{}");
    write(&codex.join("memories/.hidden"), "x");

    let files = agent_memory_files(Some(&claude), Some(&codex));
    let got: Vec<(Agent, AgentMemoryKind, PathBuf)> = files
        .iter()
        .map(|f| (f.agent, f.kind, f.path.clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                Agent::ClaudeCode,
                AgentMemoryKind::ClaudeIndex,
                claude.join("MEMORY.md")
            ),
            (
                Agent::ClaudeCode,
                AgentMemoryKind::ClaudeTopic,
                claude.join("topic.md")
            ),
            (
                Agent::Codex,
                AgentMemoryKind::Codex,
                codex.join("memories_v2").join("summary.md")
            ),
            (
                Agent::Codex,
                AgentMemoryKind::Codex,
                codex.join("memories").join("old.json")
            ),
        ]
    );

    let index = claude.join("MEMORY.md");
    let roots = vec![claude, codex];
    let doc = read_agent_memory_file(&index, &roots, &NoFilter).unwrap();
    assert_eq!(doc.text, "- [topic](topic.md)");
    write(&tmp.path().join("elsewhere.md"), "x");
    let err =
        read_agent_memory_file(&tmp.path().join("elsewhere.md"), &roots, &NoFilter).unwrap_err();
    assert!(matches!(err, Error::PathNotAllowed { .. }), "{err:?}");
}

#[test]
fn a_walk_should_stop_at_the_byte_limit_and_read_only_heads_when_asked() {
    let (_tmp, dir) = notes_dir();
    for i in 0..10 {
        write(
            &dir.root().join(format!("n{i}.md")),
            &format!(
                "---\ntitle: Note {i}\ntags: [t{i}]\n---\n{}",
                "é".repeat(50_000)
            ),
        );
    }
    let limits = navak_notes::memory::ScanLimits {
        max_total_bytes: 300_000,
        ..navak_notes::memory::ScanLimits::default()
    };

    let mut whole = Vec::new();
    let full = dir.walk_notes(&limits, navak_notes::memory::ReadMode::Whole, &mut |n| {
        whole.push(n.rel_path);
    });
    let mut heads = Vec::new();
    let head = dir.walk_notes(
        &limits,
        navak_notes::memory::ReadMode::Head(4097),
        &mut |n| {
            heads.push((n.title.clone(), n.tags.clone(), n.doc.text.len()));
        },
    );

    assert!(full.limited, "100 KB notes stop at a 300 KB walk");
    assert_eq!(whole.len(), 2);
    assert!(!head.limited);
    assert_eq!(heads.len(), 10);
    assert_eq!(heads[0].0, "Note 0");
    assert_eq!(heads[0].1, ["t0"]);
    // A character cut by the end of the read is dropped, not refused.
    assert!(heads.iter().all(|h| h.2 <= 4097), "{heads:?}");
}

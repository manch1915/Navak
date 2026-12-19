//! Secrets never pass the filter, edits never lose what they cannot parse, and nothing
//! grows faster than the input. Test names start with the number of the rule they check.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use navak_notes::instructions::{
    Agent, Load, Origin, Request, SourceStatus, WriteRoots, preview, read_file, resolve,
};
use navak_notes::memory::{Draft, MAX_NOTE_BYTES, MemoryDir, NoteUpdate, ScanLimits};
use navak_notes::{Error, NoFilter, Value};
use navak_redact::{KnownSecrets, Lang, Redactor, Rules};

const SECRET: &str = "zq8-very-secret-value-0042";
const LABEL: &str = "‹secret: known-secret›";

fn redactor() -> Redactor {
    Redactor::new(
        Rules::builtin().unwrap(),
        KnownSecrets::from_values([SECRET]),
        Lang::En,
    )
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

/// A plain (not `\\?\`) absolute path of a new temporary folder.
fn temp() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
    (tmp, root)
}

fn notes() -> (tempfile::TempDir, MemoryDir) {
    let (tmp, root) = temp();
    let dir = root.join("notes");
    fs::create_dir_all(&dir).unwrap();
    let dir = MemoryDir::open(&dir).unwrap();
    (tmp, dir)
}

/// Runs `f` on its own thread; false if it has not finished within `secs` seconds.
fn finishes_within(secs: u64, f: impl FnOnce() + Send + 'static) -> bool {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        f();
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(secs)).is_ok()
}

// 1. Everything written to a note, and the agent memory shown in a preview, is filtered.

#[test]
fn n1_save_text_masks_secrets_in_the_front_matter() {
    let (_tmp, dir) = notes();
    let text = format!("---\ntitle: key {SECRET}\ntags:\n- {SECRET}\n---\nbody {SECRET}\n");
    dir.save_text("s.md", &text, None, &redactor()).unwrap();
    let on_disk = fs::read_to_string(dir.root().join("s.md")).unwrap();
    assert!(!on_disk.contains(SECRET), "secret on disk:\n{on_disk}");
    let note = dir.read("s.md").unwrap();
    assert_eq!(note.title, format!("key {LABEL}"));
    assert_eq!(
        note.front.as_ref().and_then(|f| f.get("tags")),
        Some(&Value::List(vec![LABEL.to_owned()]))
    );
}

#[test]
fn n1_a_secret_the_front_matter_cannot_hold_masked_is_refused() {
    let (_tmp, dir) = notes();
    let text = format!("---\nmeta: {{ token: {SECRET} }}\n---\nbody\n");
    let result = dir.save_text("m.md", &text, None, &redactor());
    assert!(
        matches!(result, Err(Error::Invalid(_))),
        "an unmaskable secret must be refused, got {result:?}"
    );
    assert!(!dir.root().join("m.md").exists());
}

#[test]
fn n1_update_and_drafts_mask_tags() {
    let (_tmp, dir) = notes();
    write(&dir.root().join("u.md"), "---\ntitle: U\n---\nbody\n");
    let note = dir.read("u.md").unwrap();
    dir.update(
        "u.md",
        &NoteUpdate {
            tags: Some(vec![format!("t-{SECRET}")]),
            ..NoteUpdate::default()
        },
        &note.doc.fingerprint,
        &redactor(),
    )
    .unwrap();
    let on_disk = fs::read_to_string(dir.root().join("u.md")).unwrap();
    assert!(!on_disk.contains(SECRET), "secret in tags:\n{on_disk}");

    let mut draft = Draft::capture("text", None, Some("D".into()), None);
    draft.tags = vec![SECRET.to_owned()];
    let saved = dir.commit_draft(&draft, &redactor()).unwrap();
    let on_disk = fs::read_to_string(saved.path()).unwrap();
    assert!(
        !on_disk.contains(SECRET),
        "secret in draft tags:\n{on_disk}"
    );
}

#[test]
fn n1_preview_masks_agent_memory_and_keeps_segments_exact() {
    let (_tmp, root) = temp();
    let cwd = root.join("repo");
    let memory = root.join("mem").join("MEMORY.md");
    write(&cwd.join("CLAUDE.md"), &format!("rules {SECRET} end\n"));
    write(&memory, &format!("- remember {SECRET} please\n- more\n"));
    let mut request = Request::new(Agent::ClaudeCode, &cwd);
    request.top = Some(root);
    request.auto_memory = Some(memory.clone());

    let p = preview(&request, &redactor());
    let rules_part = format!("rules {SECRET} end\n");
    assert!(
        p.text.starts_with(&rules_part),
        "rules are not masked unless asked"
    );
    assert!(
        p.text
            .ends_with(&format!("- remember {LABEL} please\n- more\n")),
        "memory not masked:\n{}",
        p.text
    );
    let mem_index = p.sources.iter().position(|s| s.path == memory).unwrap();
    let mut saw_label = false;
    for seg in &p.segments {
        let file = fs::read(&p.sources[seg.source].path).unwrap();
        let shown = &p.text.as_bytes()[seg.text.clone()];
        let stored = &file[seg.file.clone()];
        if shown == LABEL.as_bytes() {
            assert_eq!(seg.source, mem_index);
            assert_eq!(stored, SECRET.as_bytes(), "the label maps to the secret");
            saw_label = true;
        } else {
            assert_eq!(shown, stored, "segment {seg:?}");
        }
    }
    assert!(saw_label, "a segment of its own for the masked secret");

    request.mask_rules = true;
    let p = preview(&request, &redactor());
    assert!(!p.text.contains(SECRET), "{}", p.text);
}

#[test]
fn n1_read_file_masks_and_says_so() {
    let (_tmp, root) = temp();
    let path = root.join("CLAUDE.md");
    write(&path, &format!("token {SECRET}\n"));
    let roots = WriteRoots::new(vec![root]).unwrap();
    let doc = read_file(&path, &roots, &redactor()).unwrap();
    assert_eq!(doc.text, format!("token {LABEL}\n"));
    assert!(doc.masked);
    let plain = read_file(&path, &roots, &NoFilter).unwrap();
    assert!(!plain.masked);
}

// 2. Front matter the crate cannot read is kept, and edits that cannot be made safely fail.

#[test]
fn n2_update_refuses_a_header_it_cannot_edit_safely() {
    let (_tmp, dir) = notes();
    let text = "---\n{\"title\": \"A\", \"tags\": [\"x\"]}\n---\nbody\n";
    write(&dir.root().join("j.md"), text);
    let note = dir.read("j.md").unwrap();
    let result = dir.update(
        "j.md",
        &NoteUpdate {
            title: Some("B".into()),
            ..NoteUpdate::default()
        },
        &note.doc.fingerprint,
        &NoFilter,
    );
    assert!(
        matches!(result, Err(Error::Invalid(_))),
        "a header that cannot be read must refuse the edit, got {:?}",
        result.map(|n| n.doc.text)
    );
    assert_eq!(fs::read_to_string(dir.root().join("j.md")).unwrap(), text);
}

#[test]
fn n2_editing_a_neighbour_keeps_quoted_keys_and_flow_lines() {
    let (_tmp, dir) = notes();
    let text =
        "---\ntitle: Old\n\"weird: key\": v\n[a, b]\n{x: 1}\n'single': w\ntags: [t]\n---\nbody\n";
    write(&dir.root().join("q.md"), text);
    let note = dir.read("q.md").unwrap();
    let front = note.front.as_ref().unwrap();
    assert_eq!(front.get("weird: key").and_then(|v| v.as_str()), Some("v"));
    assert_eq!(front.get("single").and_then(|v| v.as_str()), Some("w"));
    dir.update(
        "q.md",
        &NoteUpdate {
            title: Some("New".into()),
            tags: Some(vec!["u".into()]),
            ..NoteUpdate::default()
        },
        &note.doc.fingerprint,
        &NoFilter,
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(dir.root().join("q.md")).unwrap(),
        "---\ntitle: New\n\"weird: key\": v\n[a, b]\n{x: 1}\n'single': w\ntags:\n- u\n---\nbody\n"
    );
}

// 5. Parsing grows linearly with the note.

#[test]
fn n5_a_note_full_of_distinct_tags_parses_quickly() {
    let (tmp, dir) = notes();
    let mut text = String::from("# Tags\n");
    let mut i = 0;
    while (text.len() as u64) < MAX_NOTE_BYTES - 64 {
        text.push_str(&format!("- [t] #tag{i}\n"));
        i += 1;
    }
    write(&dir.root().join("tags.md"), &text);
    let done = finishes_within(2, move || {
        let note = dir.read("tags.md").unwrap();
        assert!(note.tags.len() > 100_000);
    });
    drop(tmp);
    assert!(done, "a note of {i} distinct tags took longer than 2 s");
}

#[test]
fn n5_a_line_of_backticks_parses_quickly() {
    let (tmp, dir) = notes();
    // Starts with a letter, so the line is text and not a code fence.
    let text = format!("x{}", "`".repeat(MAX_NOTE_BYTES as usize - 16));
    write(&dir.root().join("ticks.md"), &text);
    let done = finishes_within(2, move || {
        let note = dir.read("ticks.md").unwrap();
        assert!(note.relations.is_empty());
    });
    drop(tmp);
    assert!(done, "a 4 MiB line of backticks took longer than 2 s");
}

#[test]
fn n5_import_scan_of_backtick_runs_is_quick() {
    let (tmp, root) = temp();
    let cwd = root.join("repo");
    // Runs of 1, 2, 3 … backticks: none closes another.
    let mut text = String::new();
    let mut n = 1;
    while text.len() < 3_500_000 {
        text.push_str(&"`".repeat(n));
        text.push('a');
        n += 1;
    }
    write(&cwd.join("CLAUDE.md"), &text);
    let mut request = Request::new(Agent::ClaudeCode, &cwd);
    request.top = Some(root);
    let done = finishes_within(2, move || {
        let p = preview(&request, &NoFilter);
        assert_eq!(p.text.len(), text.len());
    });
    drop(tmp);
    assert!(
        done,
        "looking for imports in {n} backtick runs took longer than 2 s"
    );
}

// 6. Every walk has bounds, and folders for writing are a type of their own.

#[test]
fn n6_rules_folders_are_walked_with_depth_and_folder_limits() {
    let (_tmp, root) = temp();
    let cwd = root.join("repo");
    let rules = cwd.join(".claude").join("rules");
    write(&rules.join("top.md"), "top");
    let mut deep = rules.clone();
    for i in 0..6 {
        deep = deep.join(format!("d{i}"));
    }
    write(&deep.join("deep.md"), "deep");
    for name in ["a", "b", "c", "e"] {
        write(&rules.join(name).join("r.md"), name);
    }
    let mut request = Request::new(Agent::ClaudeCode, &cwd);
    request.top = Some(root);
    request.limits.max_rule_depth = 3;
    request.limits.max_rule_dirs = 3;
    let rule_files: Vec<PathBuf> = resolve(&request)
        .into_iter()
        .filter(|f| f.origin == Origin::ProjectRule && f.load == Load::Startup)
        .map(|f| f.path)
        .collect();
    assert!(
        !rule_files.contains(&deep.join("deep.md")),
        "{rule_files:?}"
    );
    assert!(rule_files.contains(&rules.join("top.md")));
    // `top.md` plus the files of at most three folders.
    assert!(rule_files.len() <= 4, "{rule_files:?}");
}

#[test]
fn n6_scan_stops_at_the_folder_and_entry_limits() {
    let (_tmp, dir) = notes();
    for i in 0..10 {
        write(&dir.root().join(format!("f{i}")).join("n.md"), "# N");
    }
    let scan = dir.scan(&ScanLimits {
        max_dirs: 3,
        ..ScanLimits::default()
    });
    assert!(scan.notes.len() <= 2, "{} notes", scan.notes.len());
    assert!(scan.limited);

    let (_tmp, dir) = notes();
    for i in 0..10 {
        write(&dir.root().join(format!("n{i}.md")), "# N");
    }
    let scan = dir.scan(&ScanLimits {
        max_entries_per_dir: 4,
        ..ScanLimits::default()
    });
    assert!(scan.notes.len() <= 4, "{} notes", scan.notes.len());
    assert!(scan.limited);
}

#[test]
fn n6_write_roots_refuse_a_drive_root_and_relative_paths() {
    let (_tmp, root) = temp();
    let drive = root.ancestors().last().unwrap().to_owned();
    assert!(WriteRoots::new(vec![drive.clone()]).is_err(), "{drive:?}");
    assert!(WriteRoots::new(vec![PathBuf::from("relative")]).is_err());
    assert!(WriteRoots::new(vec![root.join("a").join("..")]).is_err());
    assert!(WriteRoots::new(vec![root.clone()]).is_ok());
    // The preview's folders hold the drive root; they are a different type.
    let request = Request::new(Agent::ClaudeCode, &root);
    assert!(request.read_roots().as_slice().contains(&drive));
    let _ = SourceStatus::Later;
}

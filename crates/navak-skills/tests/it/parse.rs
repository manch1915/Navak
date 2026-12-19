//! Parsing `SKILL.md` and skill folders, including malformed input.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use navak_skills::Error;
use navak_skills::skill::{
    EntryKind, ParseNote, ReadLimits, SkillFile, parse_skill_md, read_skill_dir, skill_from_files,
    split_tool_list, validate_name,
};

fn write(dir: &std::path::Path, rel: &str, bytes: &[u8]) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

#[test]
fn full_front_matter() {
    let text = "\u{FEFF}---\r\nname: pdf-tools\r\ndescription: >-\r\n  Work with PDF\r\n  files.\r\nwhen_to_use: when a PDF is mentioned\r\nallowed-tools: Bash(git add:*), Read Write\r\ndisable-model-invocation: true\r\nuser-invocable: \"false\"\r\nshell: powershell\r\ncontext: fork\r\nagent: Explore\r\nhooks:\r\n  PreToolUse: []\r\npaths: [\"*.pdf\", docs/**]\r\nlicense: MIT\r\nmetadata:\r\n  version: 2\r\n  author: someone\r\nargument-hint: \"[file]\"\r\n---\r\n# Title\r\nBody line\r\n";
    let p = parse_skill_md(text.as_bytes());
    assert!(p.notes.is_empty(), "{:?}", p.notes);
    let fm = &p.frontmatter;
    assert_eq!(fm.name.as_deref(), Some("pdf-tools"));
    assert_eq!(fm.description.as_deref(), Some("Work with PDF files."));
    assert_eq!(fm.allowed_tools, ["Bash(git add:*)", "Read", "Write"]);
    assert_eq!(fm.disable_model_invocation, Some(true));
    assert_eq!(fm.user_invocable, Some(false));
    assert_eq!(fm.shell.as_deref(), Some("powershell"));
    assert_eq!(fm.context.as_deref(), Some("fork"));
    assert!(fm.hooks.is_some());
    assert_eq!(fm.paths, ["*.pdf", "docs/**"]);
    assert_eq!(fm.metadata.get("version").map(String::as_str), Some("2"));
    assert!(fm.extra.contains_key("argument-hint"));
    assert_eq!(p.body_line, 22);
    assert!(p.body.starts_with("# Title"));
}

#[test]
fn broken_yaml_is_a_note_and_the_folder_names_the_skill() {
    let md = b"---\nname: [unclosed\ndescription: x\n---\nFirst line of body\n".to_vec();
    let skill = skill_from_files("my-skill", vec![SkillFile::new("SKILL.md", md)]).unwrap();
    assert!(
        skill
            .notes
            .iter()
            .any(|n| matches!(n, ParseNote::InvalidYaml { .. }))
    );
    assert_eq!(skill.name, "my-skill");
    assert_eq!(skill.description, "First line of body");
    assert!(skill.notes.contains(&ParseNote::NameMissing));
    assert!(skill.notes.contains(&ParseNote::DescriptionMissing));
}

#[test]
fn other_malformed_front_matter() {
    let unclosed = parse_skill_md(b"---\nname: x\nno end");
    assert_eq!(unclosed.notes, [ParseNote::UnclosedFrontmatter]);
    let none = parse_skill_md(b"# Just markdown\n");
    assert_eq!(none.notes, [ParseNote::NoFrontmatter]);
    let list = parse_skill_md(b"---\n- a\n- b\n---\nbody");
    assert_eq!(list.notes, [ParseNote::FrontmatterNotMapping]);
    let wrong = parse_skill_md(
        b"---\nname: ok\nallowed-tools: {a: 1}\nuser-invocable: maybe\nmetadata: 5\n---\n",
    );
    assert_eq!(wrong.notes.len(), 3, "{:?}", wrong.notes);
    assert!(wrong.frontmatter.allowed_tools.is_empty());
    let empty = parse_skill_md(b"---\n---\nbody");
    assert!(empty.notes.is_empty());
    let huge = format!("---\nname: x\ndescription: {}\n---\n", "y".repeat(70_000));
    assert_eq!(
        parse_skill_md(huge.as_bytes()).notes,
        [ParseNote::FrontmatterTooLarge]
    );
    // Deeply nested and aliased YAML does not hang or panic.
    let bomb = "---\na: &a [x, x, x, x, x, x, x, x, x]\nb: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a]\nc: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b]\nd: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c]\ne: &e [*d, *d, *d, *d, *d, *d, *d, *d, *d]\nf: [*e, *e, *e, *e, *e, *e, *e, *e, *e]\n---\n";
    let _ = parse_skill_md(bomb.as_bytes());
    let nested = format!("---\nx: {}{}\n---\n", "[".repeat(5000), "]".repeat(5000));
    let _ = parse_skill_md(nested.as_bytes());
}

#[test]
fn not_utf8_is_read_with_replacements() {
    let mut md = b"---\nname: latin\ndescription: caf".to_vec();
    md.push(0xE9);
    md.extend_from_slice(b"\n---\nbody\n");
    let p = parse_skill_md(&md);
    assert!(p.notes.contains(&ParseNote::NotUtf8));
    assert_eq!(p.frontmatter.name.as_deref(), Some("latin"));
    assert!(p.frontmatter.description.unwrap().contains('\u{FFFD}'));
}

#[test]
fn name_rules_of_the_standard() {
    assert!(validate_name("pdf-tools2").is_ok());
    for bad in ["", "PDF", "a--b", "-a", "a-", "a_b", "ё", &"a".repeat(65)] {
        assert!(validate_name(bad).is_err(), "{bad:?}");
    }
    let md = b"---\nname: Other_Name\ndescription: d\n---\n".to_vec();
    let s = skill_from_files("folder", vec![SkillFile::new("SKILL.md", md)]).unwrap();
    assert!(
        s.notes
            .iter()
            .any(|n| matches!(n, ParseNote::NameInvalid { .. }))
    );
    assert!(
        s.notes
            .iter()
            .any(|n| matches!(n, ParseNote::NameDiffersFromFolder { .. }))
    );
}

#[test]
fn tool_lists() {
    assert_eq!(
        split_tool_list("Bash(npm run test), Read,Grep  mcp__x__y"),
        ["Bash(npm run test)", "Read", "Grep", "mcp__x__y"]
    );
}

#[test]
fn folder_with_large_files_and_limits() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("big-skill");
    write(
        &dir,
        "SKILL.md",
        b"---\nname: big-skill\ndescription: d\n---\nbody\n",
    );
    write(&dir, "data/huge.txt", &vec![b'x'; 5000]);
    write(&dir, "notes.md", b"small");
    let limits = ReadLimits {
        max_file_bytes: 1000,
        ..ReadLimits::default()
    };
    let skill = read_skill_dir(&dir, &limits).unwrap();
    assert_eq!(skill.name, "big-skill");
    let huge = skill.file("data/huge.txt").unwrap();
    assert_eq!(huge.size, 5000);
    assert!(huge.contents.is_none());
    assert!(skill.notes.contains(&ParseNote::NotLoaded {
        path: "data/huge.txt".into(),
        size: 5000
    }));
    assert_eq!(skill.files.len(), 3);
    assert_eq!(skill.files[0].kind, EntryKind::File);

    // A SKILL.md over the limit is parsed from its start.
    let dir2 = tmp.path().join("long");
    let mut md = b"---\nname: long\ndescription: d\n---\n".to_vec();
    md.extend(vec![b'z'; 5000]);
    write(&dir2, "SKILL.md", &md);
    let s2 = read_skill_dir(&dir2, &limits).unwrap();
    assert_eq!(s2.name, "long");
    assert!(s2.notes.contains(&ParseNote::SkillMdTruncated));

    // Too many files.
    let dir3 = tmp.path().join("many");
    write(&dir3, "SKILL.md", b"---\nname: many\ndescription: d\n---\n");
    for i in 0..20 {
        write(&dir3, &format!("f{i}.md"), b"x");
    }
    let few = ReadLimits {
        max_files: 5,
        ..ReadLimits::default()
    };
    let s3 = read_skill_dir(&dir3, &few);
    // SKILL.md may or may not be among the first five; either way no panic and a note.
    if let Ok(s3) = s3 {
        assert!(s3.notes.contains(&ParseNote::TooManyFiles(5)));
    }
}

#[test]
fn folder_without_skill_md() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "README.md", b"x");
    assert!(matches!(
        read_skill_dir(tmp.path(), &ReadLimits::default()),
        Err(Error::MissingSkillMd(_))
    ));
    assert!(matches!(
        read_skill_dir(&tmp.path().join("missing"), &ReadLimits::default()),
        Err(Error::Io { .. })
    ));
}

#[test]
fn listing_cost() {
    let md = format!(
        "---\nname: c\ndescription: {}\nwhen_to_use: {}\n---\nbody text",
        "d".repeat(1000),
        "w".repeat(1000)
    );
    let s = skill_from_files("c", vec![SkillFile::new("SKILL.md", md.into_bytes())]).unwrap();
    assert_eq!(s.listing_chars(), 1536);
    assert_eq!(s.body_chars(), 9);
}

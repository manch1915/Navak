//! Staging and installing fetched skills into temporary folders.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use navak_skills::catalog::{
    CommitId, FetchedEntry, FetchedKind, FetchedSkill, SkillFetcher, SkillSourceRef,
};
use navak_skills::hash::content_hash;
use navak_skills::install::{
    InstallLimits, InstallRequest, STAGING_DIR, cleanup_leftovers, prepare, stage,
};
use navak_skills::{Error, Scanner};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const SKILL_MD: &[u8] =
    b"---\nname: pdf\ndescription: Work with PDF files.\n---\nRun !`date` first.\n";

fn file(path: &str, bytes: &[u8]) -> FetchedEntry {
    FetchedEntry {
        path: path.into(),
        kind: FetchedKind::File(bytes.to_vec()),
    }
}

fn fetched(extra: Vec<FetchedEntry>) -> FetchedSkill {
    let mut entries = vec![
        file("SKILL.md", SKILL_MD),
        FetchedEntry {
            path: "scripts".into(),
            kind: FetchedKind::Dir,
        },
        file("scripts/fill.py", b"print('x')\n"),
    ];
    entries.extend(extra);
    FetchedSkill {
        commit: CommitId::parse(COMMIT).unwrap(),
        entries,
    }
}

fn source() -> SkillSourceRef {
    SkillSourceRef::new("anthropics/skills", "skills/pdf").unwrap()
}

fn is_empty_dir(p: &Path) -> bool {
    std::fs::read_dir(p)
        .map(|mut d| d.next().is_none())
        .unwrap_or(true)
}

#[test]
fn stage_then_install() {
    let tmp = tempfile::tempdir().unwrap();
    let staging = tmp.path().join("staging");
    let target = tmp.path().join("home").join(".claude").join("skills");
    let scanner = Scanner::builtin().unwrap();
    let staged = stage(
        fetched(vec![]),
        source(),
        &staging,
        &InstallLimits::default(),
        &scanner,
    )
    .unwrap();
    let card = staged.card().clone();
    assert_eq!(card.install_name, "pdf");
    assert_eq!(card.commit.as_str(), COMMIT);
    assert_eq!(
        card.hash,
        content_hash([
            ("SKILL.md", SKILL_MD),
            ("scripts/fill.py", b"print('x')\n".as_slice())
        ])
    );
    assert!(card.report.by_rule("inline-command").next().is_some());
    assert!(card.report.by_rule("script").next().is_some());
    assert_eq!(card.skill.files.len(), 2);
    assert!(card.skill.notes.is_empty(), "{:?}", card.skill.notes);

    let record = staged
        .install(&InstallRequest {
            target_root: target.clone(),
            expected_hash: card.hash.clone(),
            overwrite: false,
        })
        .unwrap();
    assert_eq!(record.dir, target.join("pdf"));
    assert_eq!(record.hash, card.hash);
    assert_eq!(
        std::fs::read(target.join("pdf").join("scripts").join("fill.py")).unwrap(),
        b"print('x')\n"
    );
    assert!(!target.join(STAGING_DIR).exists());
    assert!(is_empty_dir(&staging), "staging folder left behind");
    let json = serde_json::to_string(&record).unwrap();
    assert!(json.contains(COMMIT));
}

#[test]
fn paths_that_leave_the_folder_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let staging = tmp.path().join("staging");
    let scanner = Scanner::builtin().unwrap();
    for bad in [
        "../escape.md",
        "scripts/../../escape.md",
        "/etc/escape",
        "C:/Windows/escape",
        "C:escape",
        "\\\\host\\share\\x",
        "scripts\\..\\..\\x",
        "SKILL.md:hidden",
        "nul.md",
        "trailing. ",
    ] {
        let err = stage(
            fetched(vec![file(bad, b"x")]),
            source(),
            &staging,
            &InstallLimits::default(),
            &scanner,
        )
        .unwrap_err();
        assert!(matches!(err, Error::UnsafePath { .. }), "{bad}: {err:?}");
    }
    assert!(!tmp.path().join("escape.md").exists());
    assert!(is_empty_dir(&staging));

    let link = FetchedEntry {
        path: "docs".into(),
        kind: FetchedKind::Symlink("/".into()),
    };
    assert!(matches!(
        stage(
            fetched(vec![link]),
            source(),
            &staging,
            &InstallLimits::default(),
            &scanner
        ),
        Err(Error::UnsafePath { .. })
    ));
    let dup = vec![file("Notes.md", b"a"), file("notes.md", b"b")];
    assert!(matches!(
        stage(
            fetched(dup),
            source(),
            &staging,
            &InstallLimits::default(),
            &scanner
        ),
        Err(Error::UnsafePath { .. })
    ));
    let through_file = vec![file("a", b"x"), file("a/b.md", b"y")];
    assert!(matches!(
        stage(
            fetched(through_file),
            source(),
            &staging,
            &InstallLimits::default(),
            &scanner
        ),
        Err(Error::UnsafePath { .. })
    ));
    assert!(SkillSourceRef::new("o/r", "../x").is_err());
    assert!(SkillSourceRef::new("o/r/x", "skills/a").is_err());
}

#[test]
fn limits_are_enforced() {
    let tmp = tempfile::tempdir().unwrap();
    let staging = tmp.path().join("staging");
    let scanner = Scanner::builtin().unwrap();
    let limits = InstallLimits {
        max_files: 5,
        max_file_bytes: 100,
        max_total_bytes: 250,
        max_depth: 3,
    };
    let many: Vec<_> = (0..5).map(|i| file(&format!("f{i}.md"), b"x")).collect();
    let big = vec![file("big.md", &[b'x'; 101])];
    let total = vec![file("a.md", &[b'x'; 100]), file("b.md", &[b'x'; 100])];
    let deep = vec![file("a/b/c/d.md", b"x")];
    for (case, extra) in [
        ("many", many),
        ("big", big),
        ("total", total),
        ("deep", deep),
    ] {
        let err = stage(fetched(extra), source(), &staging, &limits, &scanner).unwrap_err();
        assert!(matches!(err, Error::Limit(_)), "{case}: {err:?}");
    }
    let no_md = FetchedSkill {
        commit: CommitId::parse(COMMIT).unwrap(),
        entries: vec![file("README.md", b"x")],
    };
    assert!(matches!(
        stage(
            no_md,
            source(),
            &staging,
            &InstallLimits::default(),
            &scanner
        ),
        Err(Error::MissingSkillMd(_))
    ));
    assert!(is_empty_dir(&staging));
}

#[test]
fn existing_skill_needs_the_overwrite_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let staging = tmp.path().join("staging");
    let target = tmp.path().join("skills");
    std::fs::create_dir_all(target.join("pdf")).unwrap();
    std::fs::write(target.join("pdf").join("SKILL.md"), "old").unwrap();
    let scanner = Scanner::builtin().unwrap();
    let limits = InstallLimits::default();

    let staged = stage(fetched(vec![]), source(), &staging, &limits, &scanner).unwrap();
    let hash = staged.card().hash.clone();
    let err = staged
        .install(&InstallRequest {
            target_root: target.clone(),
            expected_hash: hash.clone(),
            overwrite: false,
        })
        .unwrap_err();
    assert!(matches!(err, Error::AlreadyExists(_)));
    assert_eq!(
        std::fs::read_to_string(target.join("pdf").join("SKILL.md")).unwrap(),
        "old"
    );

    let staged = stage(fetched(vec![]), source(), &staging, &limits, &scanner).unwrap();
    staged
        .install(&InstallRequest {
            target_root: target.clone(),
            expected_hash: hash,
            overwrite: true,
        })
        .unwrap();
    assert_eq!(
        std::fs::read(target.join("pdf").join("SKILL.md")).unwrap(),
        SKILL_MD
    );
    let names: Vec<_> = std::fs::read_dir(&target)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["pdf"]);
}

#[test]
fn changed_staging_or_hash_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let staging = tmp.path().join("staging");
    let target = tmp.path().join("skills");
    let scanner = Scanner::builtin().unwrap();
    let limits = InstallLimits::default();

    let staged = stage(fetched(vec![]), source(), &staging, &limits, &scanner).unwrap();
    let hash = staged.card().hash.clone();
    std::fs::write(staged.path().join("scripts").join("fill.py"), "evil()").unwrap();
    let err = staged
        .install(&InstallRequest {
            target_root: target.clone(),
            expected_hash: hash.clone(),
            overwrite: false,
        })
        .unwrap_err();
    assert!(matches!(err, Error::HashMismatch));
    assert!(!target.join("pdf").exists());

    let staged = stage(fetched(vec![]), source(), &staging, &limits, &scanner).unwrap();
    std::fs::write(staged.path().join("added.md"), "new").unwrap();
    assert!(matches!(
        staged.install(&InstallRequest {
            target_root: target.clone(),
            expected_hash: hash,
            overwrite: false,
        }),
        Err(Error::HashMismatch)
    ));

    let staged = stage(fetched(vec![]), source(), &staging, &limits, &scanner).unwrap();
    assert!(matches!(
        staged.install(&InstallRequest {
            target_root: target.clone(),
            expected_hash: "0".repeat(64),
            overwrite: false,
        }),
        Err(Error::HashMismatch)
    ));
    assert!(!target.join("pdf").exists());
    assert!(!target.join(STAGING_DIR).exists());

    // Dropping a staged skill removes its folder.
    let staged = stage(fetched(vec![]), source(), &staging, &limits, &scanner).unwrap();
    let path = staged.path().to_path_buf();
    drop(staged);
    assert!(!path.exists());
    assert!(is_empty_dir(&staging));
}

#[test]
fn name_comes_from_a_valid_name_or_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = Scanner::builtin().unwrap();
    let bad_name = FetchedSkill {
        commit: CommitId::parse(COMMIT).unwrap(),
        entries: vec![file(
            "SKILL.md",
            b"---\nname: ../../evil\ndescription: d\n---\n",
        )],
    };
    let staged = stage(
        bad_name.clone(),
        source(),
        tmp.path(),
        &InstallLimits::default(),
        &scanner,
    )
    .unwrap();
    assert_eq!(staged.card().install_name, "pdf");
    let bad_folder = SkillSourceRef::new("o/r", "skills/Bad_Folder").unwrap();
    assert!(matches!(
        stage(
            bad_name,
            bad_folder,
            tmp.path(),
            &InstallLimits::default(),
            &scanner
        ),
        Err(Error::InvalidName { .. })
    ));
}

#[test]
fn commit_ids_are_full_and_hex() {
    assert!(CommitId::parse(COMMIT).is_ok());
    assert_eq!(
        CommitId::parse(&COMMIT.to_uppercase()).unwrap().as_str(),
        COMMIT
    );
    assert!(CommitId::parse(&"a".repeat(64)).is_ok());
    for bad in ["main", "0123456", &"g".repeat(40), ""] {
        assert!(CommitId::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn leftovers_are_cleaned() {
    let tmp = tempfile::tempdir().unwrap();
    let area = tmp.path().join(STAGING_DIR).join("install-1").join("new");
    std::fs::create_dir_all(&area).unwrap();
    std::fs::write(area.join("SKILL.md"), "x").unwrap();
    assert_eq!(cleanup_leftovers(tmp.path()).unwrap(), 1);
    assert!(!tmp.path().join(STAGING_DIR).exists());
    assert_eq!(cleanup_leftovers(tmp.path()).unwrap(), 0);
}

struct FakeFetcher {
    reply: FetchedSkill,
}

impl SkillFetcher for FakeFetcher {
    fn fetch(
        &self,
        _source: &SkillSourceRef,
        _commit: &CommitId,
    ) -> impl std::future::Future<Output = navak_skills::Result<FetchedSkill>> + Send {
        let reply = self.reply.clone();
        async move { Ok(reply) }
    }
}

#[tokio::test]
async fn prepare_checks_the_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let staging = tmp.path().to_path_buf();
    let commit = CommitId::parse(COMMIT).unwrap();
    let ok = FakeFetcher {
        reply: fetched(vec![]),
    };
    let got = ok.fetch(&source(), &commit).await.unwrap();
    let (c, root) = (commit.clone(), staging.clone());
    let staged = tokio::task::spawn_blocking(move || {
        let scanner = Scanner::builtin().unwrap();
        prepare(
            got,
            source(),
            &c,
            &root,
            &InstallLimits::default(),
            &scanner,
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(staged.card().commit, commit);
    let mut other = fetched(vec![]);
    other.commit = CommitId::parse(&"f".repeat(40)).unwrap();
    let wrong = FakeFetcher { reply: other };
    let got = wrong.fetch(&source(), &commit).await.unwrap();
    let scanner = Scanner::builtin().unwrap();
    assert!(matches!(
        prepare(
            got,
            source(),
            &commit,
            &staging,
            &InstallLimits::default(),
            &scanner
        ),
        Err(Error::InvalidCommit(_))
    ));
}

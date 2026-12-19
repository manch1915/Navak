//! 7.1: directory pages, ignore rules, git marks and the path guards, on a real disk.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::collections::HashSet;
use std::fs;

use common::{deny, project, rel, write};
use navak_files::{Cursor, Error, GitMarks, Node, NodeKind, Page, Root, list};

fn all(root: &Root, path: &str) -> Page<char> {
    list(root, &rel(path), None, 0, &GitMarks::new()).unwrap()
}

fn node<'a, S>(page: &'a Page<S>, name: &str) -> &'a Node<S> {
    page.nodes
        .iter()
        .find(|n| n.name == name)
        .unwrap_or_else(|| panic!("{name} not listed"))
}

#[test]
fn gitignore_rules_should_mark_entries_without_hiding_them() {
    let (dir, root) = project();
    let base = dir.path();
    write(base, ".gitignore", b"target/\n*.log\n!keep.log\n");
    write(base, "src/main.rs", b"fn main() {}\n");
    write(base, "src/.gitignore", b"gen.rs\n");
    write(base, "src/gen.rs", b"");
    write(base, "target/debug/out.bin", b"x");
    write(base, "a.log", b"");
    write(base, "keep.log", b"");
    write(base, ".env", b"A=1");

    let page = all(&root, "");
    let names: Vec<&str> = page.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(
        names,
        ["src", "target", ".env", ".gitignore", "a.log", "keep.log"],
        "directories first, .git left out"
    );
    assert!(node(&page, "target").ignored);
    assert!(node(&page, "a.log").ignored);
    assert!(!node(&page, "keep.log").ignored);
    assert!(!node(&page, "src").ignored);
    assert!(!node(&page, ".env").ignored, "dot files are not hidden");
    assert_eq!(node(&page, ".env").size, Some(3));
    assert_eq!(node(&page, "src").kind, NodeKind::Dir);
    assert_eq!(node(&page, ".env").kind, NodeKind::File);
    assert_eq!(page.total, 6);
    assert!(page.next.is_none());

    let src = all(&root, "src");
    assert!(node(&src, "gen.rs").ignored, "a nested .gitignore applies");
    assert!(!node(&src, "main.rs").ignored);
    assert_eq!(node(&src, "main.rs").path.as_slash(), "src/main.rs");

    let inside = all(&root, "target/debug");
    assert!(
        node(&inside, "out.bin").ignored,
        "everything below an ignored directory is ignored"
    );
}

#[test]
fn without_a_repository_gitignore_should_not_apply() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), ".gitignore", b"*.log\n");
    write(dir.path(), "a.log", b"");
    let root = Root::new(dir.path()).unwrap();
    assert!(!node(&all(&root, ""), "a.log").ignored);
}

#[test]
fn git_marks_should_reach_the_node_and_its_directories() {
    let (dir, root) = project();
    write(dir.path(), "src/lib.rs", b"");
    write(dir.path(), "src/main.rs", b"");
    write(dir.path(), "docs/a.md", b"");
    let marks: GitMarks<char> = [("src/main.rs".to_owned(), 'M')].into_iter().collect();

    let top = list(&root, &rel(""), None, 0, &marks).unwrap();
    assert!(node(&top, "src").marks_inside);
    assert!(!node(&top, "docs").marks_inside);
    assert_eq!(node(&top, "src").git, None);

    let src = list(&root, &rel("src"), None, 0, &marks).unwrap();
    assert_eq!(node(&src, "main.rs").git, Some('M'));
    assert_eq!(node(&src, "lib.rs").git, None);
}

#[test]
fn pages_should_cover_the_directory_once_even_when_it_changes() {
    let (dir, root) = project();
    for i in 0..25 {
        write(dir.path(), &format!("f{i:02}.txt"), b"");
    }
    let marks = GitMarks::<char>::new();
    let first = list(&root, &rel(""), None, 10, &marks).unwrap();
    assert_eq!(first.nodes.len(), 10);
    assert_eq!(first.total, 25);
    // A new entry that sorts before the cursor must not shift the next page.
    write(dir.path(), "a-new.txt", b"");
    let second = list(&root, &rel(""), first.next.as_ref(), 10, &marks).unwrap();
    let third = list(&root, &rel(""), second.next.as_ref(), 10, &marks).unwrap();
    assert!(third.next.is_none());

    let mut seen = HashSet::new();
    for page in [&first, &second, &third] {
        for n in &page.nodes {
            assert!(seen.insert(n.name.clone()), "{} listed twice", n.name);
        }
    }
    for i in 0..25 {
        assert!(seen.contains(&format!("f{i:02}.txt")));
    }

    let bad = list(
        &root,
        &rel(""),
        Some(&Cursor::from_text("9:zz")),
        10,
        &marks,
    );
    assert!(matches!(bad, Err(Error::InvalidCursor)));
}

#[test]
fn a_junction_out_of_the_root_should_be_listed_but_never_entered() {
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "secret.txt", b"secret");
    let (dir, root) = project();
    navak_win::junction::create(&dir.path().join("link"), outside.path()).unwrap();
    // A junction pointing back inside the root is not followed either.
    fs::create_dir(dir.path().join("real")).unwrap();
    navak_win::junction::create(&dir.path().join("loop"), &dir.path().join("real")).unwrap();

    let page = all(&root, "");
    assert_eq!(node(&page, "link").kind, NodeKind::Link { dir: true });
    assert_eq!(node(&page, "loop").kind, NodeKind::Link { dir: true });

    let marks = GitMarks::<char>::new();
    assert!(matches!(
        list(&root, &rel("link"), None, 0, &marks),
        Err(Error::Link)
    ));
    assert!(matches!(
        list(&root, &rel("loop"), None, 0, &marks),
        Err(Error::Link)
    ));
    let read = navak_files::read(&root, &rel("link/secret.txt"), &Default::default());
    assert!(matches!(read, Err(Error::Link)));
}

#[test]
fn a_root_given_through_a_junction_should_be_refused() {
    let real = tempfile::tempdir().unwrap();
    write(real.path(), "a.txt", b"");
    let holder = tempfile::tempdir().unwrap();
    let link = holder.path().join("via");
    navak_win::junction::create(&link, real.path()).unwrap();
    assert!(matches!(
        Root::new(&link),
        Err(Error::InvalidRoot("reached through a link"))
    ));
    assert!(matches!(
        Root::new(&link.join("inner")),
        Err(Error::InvalidRoot(_) | Error::NotFound)
    ));
    let root = Root::new(real.path()).unwrap();
    assert_eq!(
        root.path(),
        fs::canonicalize(real.path()).unwrap().as_path()
    );
    assert_eq!(all(&root, "").nodes.len(), 1);
}

#[test]
fn paths_longer_than_max_path_should_list_and_read() {
    let (dir, root) = project();
    let part = "d".repeat(60);
    let parts: Vec<String> = (0..6).map(|i| format!("{part}{i}")).collect();
    let deep = parts.join("/");
    let mut full = dir.path().to_path_buf();
    for p in &parts {
        full.push(p);
    }
    assert!(full.as_os_str().len() > 300);
    // `create_dir_all` and `write` take the long path through std's `\\?\` handling.
    fs::create_dir_all(&full).unwrap();
    fs::write(full.join("leaf.txt"), b"deep").unwrap();

    let page = all(&root, &deep);
    assert_eq!(page.nodes.len(), 1);
    assert_eq!(node(&page, "leaf.txt").size, Some(4));
    let file = navak_files::read(
        &root,
        &rel(&format!("{deep}/leaf.txt")),
        &Default::default(),
    )
    .unwrap();
    assert!(matches!(
        file.content,
        navak_files::Content::Text { ref text, .. } if text == "deep"
    ));
}

#[test]
fn a_directory_without_read_rights_should_say_denied_and_its_parent_should_list() {
    let (dir, root) = project();
    write(dir.path(), "locked/inner.txt", b"x");
    let _guard = deny(&dir.path().join("locked"), "(RD)");

    let result = list(&root, &rel("locked"), None, 0, &GitMarks::<char>::new());
    assert!(matches!(result, Err(Error::Denied)), "{result:?}");
    let page = all(&root, "");
    assert_eq!(node(&page, "locked").kind, NodeKind::Dir);
}

#[test]
fn wrong_targets_should_give_their_own_errors() {
    let (dir, root) = project();
    write(dir.path(), "file.txt", b"");
    let marks = GitMarks::<char>::new();
    assert!(matches!(
        list(&root, &rel("file.txt"), None, 0, &marks),
        Err(Error::NotADirectory)
    ));
    assert!(matches!(
        list(&root, &rel("missing"), None, 0, &marks),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        list(&root, &rel("file.txt/x"), None, 0, &marks),
        Err(Error::NotADirectory)
    ));
    assert!(Root::new(&dir.path().join("file.txt")).is_err());
}

//! The file tree, the viewer and the external opening, without a window.

use std::time::{Duration, Instant};

use navak_core::model::SessionId;
use navak_ipc::{FileContent, FileEncoding, FileKind, FileListing, FileMark, FileNode, FilePage};

use super::external::{self, ExternalError};
use super::viewer::{Shown, VIEW_BYTES, Viewer, visible_line};
use super::*;
use crate::engine::{ActionError, FileRefusal, PanelOp, PanelReply, PanelRequest};

fn session(id: &str) -> SessionId {
    SessionId(id.to_owned())
}

fn node(dir: &str, name: &str, kind: FileKind) -> FileNode {
    let path = if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    };
    FileNode {
        name: name.to_owned(),
        path,
        kind,
        size: (kind == FileKind::File).then_some(10),
        ignored: false,
        git: None,
        marks_inside: false,
    }
}

fn listing(dir: &str, nodes: Vec<FileNode>, next: Option<&str>) -> PanelReply {
    let total = nodes.len() as u64 + u64::from(next.is_some()) * 1000;
    PanelReply::FileListing(Box::new(FileListing {
        root: r"C:\work".to_owned(),
        path: dir.to_owned(),
        nodes,
        next_cursor: next.map(str::to_owned),
        total,
        truncated: false,
        skipped: 0,
        git: true,
    }))
}

/// The list request among `asks`, with its path, cursor and limit.
fn list_of(asks: &[PanelRequest]) -> Option<(&PanelRequest, String, Option<String>, u32)> {
    asks.iter().find_map(|ask| match &ask.op {
        PanelOp::FilesList(query) => Some((
            ask,
            query.path.clone(),
            query.cursor.clone(),
            query.limit.unwrap_or_default(),
        )),
        _ => None,
    })
}

fn watches(asks: &[PanelRequest]) -> Vec<String> {
    asks.iter()
        .filter_map(|ask| match &ask.op {
            PanelOp::FilesWatch(watch) => Some(format!("+{}", watch.path)),
            PanelOp::FilesUnwatch(watch) => Some(format!("-{}", watch.path)),
            _ => None,
        })
        .collect()
}

fn names(tree: &FileTree) -> Vec<String> {
    tree.rows()
        .iter()
        .map(|row| match row {
            Row::Node(id) => tree.node(*id).map_or("?".to_owned(), |n| n.path.clone()),
            Row::More(_) => "<more>".to_owned(),
            Row::Loading(_) => "<loading>".to_owned(),
            Row::Failed(_) => "<failed>".to_owned(),
            Row::Empty(_) => "<empty>".to_owned(),
        })
        .collect()
}

/// A tree of session `s` showing `src/` and `README.md` at the top.
fn opened() -> FileTree {
    let mut tree = FileTree::new();
    tree.follow(Some(session("s")));
    let asks = tree.show();
    assert_eq!(watches(&asks), ["+"]);
    let (ask, path, cursor, limit) = list_of(&asks).expect("the folder is listed");
    assert_eq!((path.as_str(), cursor, limit), ("", None, PAGE));
    let request = ask.request;
    assert_eq!(names(&tree), ["<loading>"]);
    let next = tree.on_answer(
        request,
        Ok(listing(
            "",
            vec![
                node("", "src", FileKind::Dir),
                node("", "README.md", FileKind::File),
            ],
            None,
        )),
    );
    assert!(next.is_empty());
    tree
}

/// Opens `src/` (the cursor on it) and answers its listing.
fn open_src(tree: &mut FileTree, files: Vec<FileNode>) {
    tree.edge(false);
    let asks = tree.expand();
    assert_eq!(watches(&asks), ["+src"]);
    let request = list_of(&asks).expect("src is listed").0.request;
    tree.on_answer(request, Ok(listing("src", files, None)));
}

#[test]
fn the_folder_is_listed_and_watched_when_the_panel_opens() {
    let tree = opened();
    assert_eq!(names(&tree), ["src", "README.md"]);
    assert_eq!(tree.watched(), [""]);
    assert_eq!(tree.root_path(), Some(r"C:\work"));
    assert!(tree.has_git());
}

#[test]
fn a_directory_opens_lazily_and_closing_it_unwatches_and_forgets_it() {
    let mut tree = opened();
    open_src(
        &mut tree,
        vec![
            node("src", "lib", FileKind::Dir),
            node("src", "main.rs", FileKind::File),
        ],
    );
    assert_eq!(names(&tree), ["src", "src/lib", "src/main.rs", "README.md"]);
    assert_eq!(tree.watched(), ["", "src"]);
    // `→` on an open directory steps into it.
    tree.expand();
    assert_eq!(tree.cursor_node().map(|n| n.path.as_str()), Some("src/lib"));
    // Open `src/lib`, then close `src`: both are unwatched, both forgotten.
    let asks = tree.expand();
    let request = list_of(&asks).expect("lib is listed").0.request;
    tree.on_answer(
        request,
        Ok(listing(
            "src/lib",
            vec![node("src/lib", "a.rs", FileKind::File)],
            None,
        )),
    );
    assert_eq!(tree.watched(), ["", "src", "src/lib"]);
    tree.edge(false);
    let asks = tree.collapse();
    let mut gone = watches(&asks);
    gone.sort();
    assert_eq!(gone, ["-src", "-src/lib"]);
    assert_eq!(tree.watched(), [""]);
    assert_eq!(names(&tree), ["src", "README.md"]);
    assert_eq!(
        tree.loaded(),
        2,
        "a closed directory keeps nothing below it"
    );
    // Closing the panel unwatches the folder too.
    let asks = tree.hide();
    assert_eq!(watches(&asks), ["-"]);
    assert!(tree.watched().is_empty());
}

#[test]
fn an_empty_directory_says_so() {
    let mut tree = opened();
    open_src(&mut tree, Vec::new());
    assert_eq!(names(&tree), ["src", "<empty>", "README.md"]);
}

#[test]
fn more_entries_come_a_page_at_a_time_and_never_twice() {
    let mut tree = FileTree::new();
    tree.follow(Some(session("s")));
    let asks = tree.show();
    let request = list_of(&asks).expect("listed").0.request;
    tree.on_answer(
        request,
        Ok(listing(
            "",
            vec![node("", "a", FileKind::File), node("", "b", FileKind::File)],
            Some("c2"),
        )),
    );
    assert_eq!(names(&tree), ["a", "b", "<more>"]);
    assert_eq!(tree.remaining(ROOT), 1000);
    tree.step(true);
    let ask = tree.step(true).expect("stepping onto «more» reads on");
    let PanelOp::FilesList(query) = &ask.op else {
        panic!("{ask:?}");
    };
    assert_eq!(query.cursor.as_deref(), Some("c2"));
    assert_eq!(names(&tree), ["a", "b", "<loading>"]);
    // While a page is read, «more» is not asked for twice.
    assert!(tree.step(true).is_none());
    tree.on_answer(
        ask.request,
        Ok(listing(
            "",
            // `b` again: the directory changed between pages.
            vec![node("", "b", FileKind::File), node("", "c", FileKind::File)],
            None,
        )),
    );
    assert_eq!(names(&tree), ["a", "b", "c"]);
}

#[test]
fn a_change_reads_only_its_directory_again_and_keeps_what_is_open_below() {
    let mut tree = opened();
    open_src(
        &mut tree,
        vec![
            node("src", "lib", FileKind::Dir),
            node("src", "old.rs", FileKind::File),
        ],
    );
    // Open `src/lib`.
    tree.step(true);
    let asks = tree.expand();
    let request = list_of(&asks).expect("lib").0.request;
    tree.on_answer(
        request,
        Ok(listing(
            "src/lib",
            vec![node("src/lib", "a.rs", FileKind::File)],
            None,
        )),
    );
    let built = tree.rows_built();
    // A change in another session or a closed directory reads nothing.
    assert!(tree.on_changed(&session("other"), "src").is_none());
    assert!(tree.on_changed(&session("s"), "README.md").is_none());
    let ask = tree
        .on_changed(&session("s"), "src")
        .expect("src is read again");
    let PanelOp::FilesList(query) = &ask.op else {
        panic!("{ask:?}");
    };
    assert_eq!(
        (query.path.as_str(), query.cursor.as_deref()),
        ("src", None)
    );
    // A second change while the read is under way waits for it.
    assert!(tree.on_changed(&session("s"), "src").is_none());
    let mut marked = node("src", "lib", FileKind::Dir);
    marked.marks_inside = true;
    let mut new = node("src", "new.rs", FileKind::File);
    new.git = Some(FileMark::Untracked);
    let next = tree.on_answer(ask.request, Ok(listing("src", vec![marked, new], None)));
    // `old.rs` is gone; the second change reads `src` once more.
    let again = list_of(&next).expect("read again after the change meanwhile");
    assert_eq!(again.1, "src");
    assert_eq!(
        names(&tree),
        [
            "src",
            "src/lib",
            "src/lib/a.rs",
            "src/new.rs",
            "<loading>",
            "README.md"
        ]
    );
    assert_eq!(
        tree.watched(),
        ["", "src", "src/lib"],
        "src/lib stays open and watched"
    );
    assert!(
        tree.rows_built() - built <= 12,
        "only src's rows were built again: {}",
        tree.rows_built() - built
    );
    let new = tree.id_of("src/new.rs").and_then(|id| tree.node(id));
    assert_eq!(new.and_then(|n| n.git), Some(FileMark::Untracked));
}

#[test]
fn a_directory_gone_is_unwatched_with_everything_below() {
    let mut tree = opened();
    open_src(&mut tree, vec![node("src", "main.rs", FileKind::File)]);
    let ask = tree
        .on_changed(&session("s"), "")
        .expect("the folder is read again");
    let next = tree.on_answer(
        ask.request,
        Ok(listing(
            "",
            vec![node("", "README.md", FileKind::File)],
            None,
        )),
    );
    assert_eq!(watches(&next), ["-src"]);
    assert_eq!(names(&tree), ["README.md"]);
    assert_eq!(tree.cursor(), 0);
}

#[test]
fn ten_thousand_rows_open_and_scroll_without_building_the_whole_list() {
    let mut tree = FileTree::new();
    tree.follow(Some(session("s")));
    let asks = tree.show();
    let request = list_of(&asks).expect("listed").0.request;
    let mut nodes: Vec<FileNode> = (0..100)
        .map(|i| node("", &format!("dir{i:03}"), FileKind::Dir))
        .collect();
    nodes.extend((0..9_900).map(|i| node("", &format!("file{i:05}.txt"), FileKind::File)));
    tree.on_answer(request, Ok(listing("", nodes, None)));
    assert_eq!(tree.rows().len(), 10_000);
    let after_load = tree.rows_built();
    // Scrolling by pages and to the end builds nothing.
    for _ in 0..100 {
        tree.page(true, 20);
    }
    tree.edge(true);
    tree.edge(false);
    assert_eq!(tree.rows_built(), after_load);
    // Open the last directory: only its rows are built.
    tree.page(true, 99);
    assert_eq!(tree.cursor_node().map(|n| n.name.as_str()), Some("dir099"));
    let asks = tree.expand();
    let request = list_of(&asks).expect("dir099").0.request;
    let children = (0..50)
        .map(|i| node("dir099", &format!("c{i}"), FileKind::File))
        .collect();
    tree.on_answer(request, Ok(listing("dir099", children, None)));
    assert_eq!(tree.rows().len(), 10_050);
    assert!(
        tree.rows_built() - after_load <= 52,
        "opening one directory built {} rows",
        tree.rows_built() - after_load
    );
    // The cursor stayed on the directory; the next row is its first child.
    assert_eq!(tree.cursor_node().map(|n| n.name.as_str()), Some("dir099"));
    tree.step(true);
    assert_eq!(
        tree.cursor_node().map(|n| n.path.as_str()),
        Some("dir099/c0")
    );
    // Closing it from inside: the cursor goes to it, then it closes.
    tree.collapse();
    assert_eq!(tree.cursor_node().map(|n| n.name.as_str()), Some("dir099"));
    tree.collapse();
    assert_eq!(tree.rows().len(), 10_000);
}

#[test]
fn another_session_unwatches_the_old_one_and_its_answers_are_dropped() {
    let mut tree = FileTree::new();
    tree.follow(Some(session("a")));
    let asks = tree.show();
    let stale = list_of(&asks).expect("listed").0.request;
    let asks = tree.follow(Some(session("b")));
    assert_eq!(watches(&asks), ["-", "+"]);
    let PanelOp::FilesUnwatch(old) = &asks[0].op else {
        panic!("{asks:?}");
    };
    assert_eq!(old.session_id, session("a"));
    tree.on_answer(
        stale,
        Ok(listing("", vec![node("", "from-a", FileKind::File)], None)),
    );
    assert_eq!(
        names(&tree),
        ["<loading>"],
        "a's listing does not show for b"
    );
}

#[test]
fn after_an_outage_every_open_directory_is_watched_and_read_again() {
    let mut tree = opened();
    open_src(&mut tree, vec![node("src", "main.rs", FileKind::File)]);
    let asks = tree.on_connected();
    let mut watched = watches(&asks);
    watched.sort();
    assert_eq!(watched, ["+", "+src"]);
    let lists = asks
        .iter()
        .filter(|ask| matches!(ask.op, PanelOp::FilesList(_)))
        .count();
    assert_eq!(lists, 2);
}

#[test]
fn a_refused_watch_says_so_and_a_failed_listing_can_be_tried_again() {
    let mut tree = FileTree::new();
    tree.follow(Some(session("s")));
    let asks = tree.show();
    let watch = asks
        .iter()
        .find(|ask| matches!(ask.op, PanelOp::FilesWatch(_)))
        .expect("watched")
        .request;
    let list = list_of(&asks).expect("listed").0.request;
    tree.on_answer(watch, Ok(PanelReply::FileRefused(FileRefusal::TooLarge)));
    assert_eq!(tree.notice(), Some(&Notice::WatchRefused));
    assert!(tree.watched().is_empty());
    tree.on_answer(list, Err(ActionError::Unavailable));
    assert_eq!(names(&tree), ["<failed>"]);
    let (opened, asks) = tree.enter();
    assert_eq!(opened, Opened::Tree);
    assert!(list_of(&asks).is_some(), "Enter on the failure reads again");
}

#[test]
fn links_are_shown_but_never_followed() {
    let mut tree = FileTree::new();
    tree.follow(Some(session("s")));
    let asks = tree.show();
    let request = list_of(&asks).expect("listed").0.request;
    tree.on_answer(
        request,
        Ok(listing(
            "",
            vec![
                node("", "junction", FileKind::DirLink),
                node("", "link.txt", FileKind::Link),
            ],
            None,
        )),
    );
    assert!(tree.expand().is_empty());
    assert_eq!(tree.notice(), Some(&Notice::Link));
    tree.step(true);
    let (opened, asks) = tree.enter();
    assert_eq!(opened, Opened::Nothing);
    assert!(asks.is_empty());
}

#[test]
fn enter_on_a_file_opens_it() {
    let mut tree = opened();
    tree.edge(true);
    let (opened, asks) = tree.enter();
    assert_eq!(opened, Opened::File("README.md".to_owned()));
    assert!(asks.is_empty());
}

#[test]
fn the_quick_search_goes_by_name_among_the_rows_shown() {
    let mut tree = opened();
    open_src(
        &mut tree,
        vec![
            node("src", "main.rs", FileKind::File),
            node("src", "readme_notes.txt", FileKind::File),
        ],
    );
    let t0 = Instant::now();
    tree.type_ahead("r", t0);
    tree.type_ahead("e", t0 + Duration::from_millis(100));
    // From the cursor (on `src`): the first name starting with «re».
    assert_eq!(
        tree.cursor_node().map(|n| n.path.as_str()),
        Some("src/readme_notes.txt")
    );
    tree.search_next();
    assert_eq!(
        tree.cursor_node().map(|n| n.path.as_str()),
        Some("README.md")
    );
    // A pause starts a new search; a part of a name matches too.
    tree.type_ahead("ain", t0 + Duration::from_secs(5));
    assert_eq!(
        tree.cursor_node().map(|n| n.path.as_str()),
        Some("src/main.rs")
    );
    tree.type_ahead("zzz", t0 + Duration::from_secs(10));
    assert_eq!(tree.notice(), Some(&Notice::NotFound("zzz".to_owned())));
    assert_eq!(
        tree.cursor_node().map(|n| n.path.as_str()),
        Some("src/main.rs")
    );
    assert!(tree.clear_search());
    assert_eq!(tree.notice(), None);
    assert!(!tree.clear_search());
}

#[test]
fn reloading_a_node_reads_that_directory_only() {
    let mut tree = opened();
    open_src(&mut tree, vec![node("src", "main.rs", FileKind::File)]);
    tree.step(true);
    let ask = tree.reload_node().expect("the file's directory is read");
    let PanelOp::FilesList(query) = &ask.op else {
        panic!("{ask:?}");
    };
    assert_eq!(query.path, "src");
}

#[test]
fn sizes_and_marks_read_short() {
    assert_eq!(size_text(512), "512 B");
    assert_eq!(size_text(1536), "1.5 KB");
    assert_eq!(size_text(50 * 1024 * 1024), "50 MB");
    assert_eq!(mark_letter(FileMark::Untracked), "U");
    assert_eq!(mark_letter(FileMark::Conflicted), "!");
}

// --- The viewer ----------------------------------------------------------------------

fn page(text: &str, offset: u64, next: Option<u64>, len: u64) -> PanelReply {
    PanelReply::FilePage(Box::new(FilePage {
        path: "a.rs".to_owned(),
        offset,
        next_offset: next,
        len,
        content: FileContent::Text {
            encoding: FileEncoding::Utf8,
            text: text.to_owned(),
            lossy: false,
        },
    }))
}

#[test]
fn a_file_is_read_page_after_page_and_lines_run_across_pages() {
    let mut viewer = Viewer::new();
    let first = viewer
        .open(session("s"), "src/a.rs")
        .expect("the first page");
    let PanelOp::FilesRead(query) = &first.op else {
        panic!("{first:?}");
    };
    assert_eq!((query.path.as_str(), query.offset), ("src/a.rs", Some(0)));
    assert_eq!(viewer.shown(), Shown::Loading);
    let second = viewer
        .on_answer(first.request, Ok(page("one\ntw", 0, Some(6), 14)))
        .expect("the next page");
    assert!(viewer.reading());
    assert!(!viewer.complete());
    let PanelOp::FilesRead(query) = &second.op else {
        panic!("{second:?}");
    };
    assert_eq!(query.offset, Some(6));
    let third = viewer
        .on_answer(second.request, Ok(page("o\n", 6, Some(8), 14)))
        .expect("and the next");
    assert!(
        viewer
            .on_answer(third.request, Ok(page("three\n", 8, None, 14)))
            .is_none()
    );
    assert!(viewer.complete());
    assert_eq!(viewer.line_count(), 3);
    assert_eq!(
        (viewer.line(0), viewer.line(1), viewer.line(2)),
        ("one", "two", "three")
    );
    viewer.edge(true);
    assert_eq!(viewer.cursor(), 2);
    viewer.step(true);
    assert_eq!(viewer.cursor(), 2);
}

#[test]
fn a_large_file_stops_at_the_viewers_limit() {
    let mut viewer = Viewer::new();
    let mut ask = viewer.open(session("s"), "big.log");
    let chunk = "x".repeat(255) + "\n";
    let page_text = chunk.repeat(1024);
    let mut offset = 0u64;
    let len = VIEW_BYTES * 3;
    let mut pages = 0;
    while let Some(request) = ask {
        pages += 1;
        assert!(pages < 100, "the viewer never stops");
        let next = offset + page_text.len() as u64;
        ask = viewer.on_answer(
            request.request,
            Ok(page(&page_text, offset, Some(next), len)),
        );
        offset = next;
    }
    assert!(viewer.cut());
    assert!(viewer.text().len() as u64 >= VIEW_BYTES);
    assert!((viewer.text().len() as u64) < VIEW_BYTES + 256 * 1024 + 1);
    assert!(viewer.complete());
}

#[test]
fn binary_and_too_large_files_show_a_stub_and_keep_no_bytes() {
    let mut viewer = Viewer::new();
    let ask = viewer.open(session("s"), "a.png").expect("read");
    viewer.on_answer(
        ask.request,
        Ok(PanelReply::FilePage(Box::new(FilePage {
            path: "a.png".to_owned(),
            offset: 0,
            next_offset: Some(10),
            len: 2048,
            content: FileContent::Binary {
                data: "iVBORw0KGgo=".to_owned(),
            },
        }))),
    );
    assert_eq!(viewer.shown(), Shown::Binary(2048));
    assert!(viewer.text().is_empty());
    assert!(!viewer.reading(), "a binary file is not read on");
    let ask = viewer.open(session("s"), "huge.bin").expect("read");
    viewer.on_answer(
        ask.request,
        Ok(PanelReply::FileRefused(FileRefusal::TooLarge)),
    );
    assert_eq!(viewer.shown(), Shown::TooLarge);
    let ask = viewer.open(session("s"), "gone.txt").expect("read");
    viewer.on_answer(ask.request, Ok(PanelReply::FileRefused(FileRefusal::Gone)));
    assert_eq!(
        viewer.shown(),
        Shown::Failed(Failure::File(FileRefusal::Gone))
    );
}

#[test]
fn an_answer_for_a_file_no_longer_shown_is_dropped() {
    let mut viewer = Viewer::new();
    let old = viewer.open(session("s"), "a.rs").expect("read");
    let _new = viewer.open(session("s"), "b.rs").expect("read");
    assert!(
        viewer
            .on_answer(old.request, Ok(page("a\n", 0, None, 2)))
            .is_none()
    );
    assert_eq!(viewer.shown(), Shown::Loading);
    assert_eq!(viewer.path(), "b.rs");
}

#[test]
fn hidden_characters_show_as_their_codes() {
    assert_eq!(visible_line("plain\tline"), None);
    assert_eq!(
        visible_line("a\u{202E}b\u{200B}c").as_deref(),
        Some("a⟨U+202E⟩b⟨U+200B⟩c")
    );
}

#[test]
fn requests_of_the_tree_and_the_viewer_are_told_apart() {
    let mut tree = FileTree::new();
    tree.follow(Some(session("s")));
    let tree_ask = tree.show().remove(0);
    let mut viewer = Viewer::new();
    let viewer_ask = viewer.open(session("s"), "a").expect("read");
    assert!(FileTree::owns(tree_ask.request) && !Viewer::owns(tree_ask.request));
    assert!(Viewer::owns(viewer_ask.request) && !FileTree::owns(viewer_ask.request));
    assert!(FileTree::owns_any(viewer_ask.request));
    assert!(!FileTree::owns_any(crate::engine::RequestId(
        crate::engine::WORKTREE_REQUESTS
    )));
}

// --- Outside ---------------------------------------------------------------------------

#[test]
fn the_full_path_stays_inside_the_folder() {
    let root = r"C:\work";
    assert_eq!(
        external::full_path(root, "src/main.rs"),
        Ok(std::path::PathBuf::from(r"C:\work\src\main.rs"))
    );
    for bad in [
        "",
        "../x",
        "src/../../x",
        "./x",
        "a//b",
        "C:/x",
        "a\\..\\b",
        "a\u{7}b",
    ] {
        assert_eq!(
            external::full_path(root, bad),
            Err(ExternalError::BadPath),
            "{bad:?}"
        );
    }
    assert_eq!(
        external::full_path("work", "a.txt"),
        Err(ExternalError::BadPath)
    );
}

#[test]
fn programs_and_scripts_are_never_opened_only_shown() {
    for risky in [
        "run.EXE", "a.bat", "x.ps1", "link.lnk", "page.url", "a.cmd.", "s.js",
    ] {
        assert!(external::is_risky(risky), "{risky}");
    }
    for plain in ["main.rs", "README.md", "noext", "a.txt", "image.png"] {
        assert!(!external::is_risky(plain), "{plain}");
    }
    let path = std::path::Path::new(r"C:\work\run.exe");
    assert_eq!(
        external::command(path, false).err(),
        Some(ExternalError::Risky)
    );
    let reveal = external::command(path, true).expect("showing it in its folder is fine");
    let args: Vec<String> = reveal
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args, [r"/select,C:\work\run.exe"]);
    assert!(
        reveal
            .get_program()
            .to_string_lossy()
            .ends_with("explorer.exe")
    );
    assert_eq!(
        external::command(std::path::Path::new(r"C:\work\a,b.txt"), true).err(),
        Some(ExternalError::Comma)
    );
}

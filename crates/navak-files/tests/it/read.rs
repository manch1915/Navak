//! 7.3: reading files in pages: encodings, binary, limits and refusals.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use common::{deny, project, rel, write};
use navak_files::{Content, Encoding, Error, FilePage, ReadOptions, Root, read};

/// Reads the whole file page by page and returns the joined text and the pages.
fn read_all_text(root: &Root, path: &str, page_bytes: usize) -> (String, Vec<FilePage>) {
    let mut text = String::new();
    let mut pages = Vec::new();
    let mut offset = 0;
    loop {
        let options = ReadOptions {
            offset,
            page_bytes,
            ..ReadOptions::default()
        };
        let page = read(root, &rel(path), &options).unwrap();
        match &page.content {
            Content::Text { text: t, lossy, .. } => {
                assert!(!lossy, "page at {offset} lost characters");
                text.push_str(t);
            }
            Content::Binary(_) => panic!("{path} read as binary"),
        }
        let next = page.next_offset;
        pages.push(page);
        match next {
            Some(n) => {
                assert!(n > offset, "no progress at {offset}");
                offset = n;
            }
            None => break,
        }
    }
    (text, pages)
}

const SAMPLE: &str = "строка один\nline two\n€ and 😀 emoji\nконец";

#[test]
fn utf8_pages_should_split_on_character_boundaries() {
    let (dir, root) = project();
    write(dir.path(), "plain.txt", SAMPLE.as_bytes());
    let (text, pages) = read_all_text(&root, "plain.txt", 16);
    assert_eq!(text, SAMPLE);
    assert!(pages.len() > 3);
    assert!(matches!(
        pages[0].content,
        Content::Text {
            encoding: Encoding::Utf8 { bom: false },
            ..
        }
    ));
}

#[test]
fn a_utf8_bom_should_be_recognised_and_left_out_of_the_text() {
    let (dir, root) = project();
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(SAMPLE.as_bytes());
    write(dir.path(), "bom.txt", &bytes);
    let (text, pages) = read_all_text(&root, "bom.txt", 16);
    assert_eq!(text, SAMPLE);
    assert_eq!(pages[0].offset, 3);
    assert!(matches!(
        pages[0].content,
        Content::Text {
            encoding: Encoding::Utf8 { bom: true },
            ..
        }
    ));
}

#[test]
fn an_offset_inside_a_character_should_move_to_the_next_one() {
    let (dir, root) = project();
    write(dir.path(), "ru.txt", "жук".as_bytes());
    let options = ReadOptions {
        offset: 1,
        ..ReadOptions::default()
    };
    let page = read(&root, &rel("ru.txt"), &options).unwrap();
    assert_eq!(page.offset, 2);
    assert!(matches!(page.content, Content::Text { ref text, .. } if text == "ук"));
}

#[test]
fn utf16_with_a_bom_should_decode_in_both_byte_orders() {
    let (dir, root) = project();
    let units: Vec<u16> = SAMPLE.encode_utf16().collect();
    let mut le = vec![0xFF, 0xFE];
    let mut be = vec![0xFE, 0xFF];
    for u in &units {
        le.extend_from_slice(&u.to_le_bytes());
        be.extend_from_slice(&u.to_be_bytes());
    }
    write(dir.path(), "le.txt", &le);
    write(dir.path(), "be.txt", &be);
    for (name, encoding) in [("le.txt", Encoding::Utf16Le), ("be.txt", Encoding::Utf16Be)] {
        // 18 bytes per page puts a page edge between the halves of the emoji.
        for page_bytes in [16, 18, 1024] {
            let (text, pages) = read_all_text(&root, name, page_bytes);
            assert_eq!(text, SAMPLE, "{name} with pages of {page_bytes}");
            assert!(matches!(pages[0].content, Content::Text { encoding: e, .. } if e == encoding));
        }
    }
}

#[test]
fn utf8_text_with_a_bad_byte_after_the_sniffed_head_should_be_lossy_text() {
    let (dir, root) = project();
    let mut bytes = vec![b'a'; navak_files::SNIFF_BYTES + 10];
    bytes.push(0xFF);
    write(dir.path(), "late.txt", &bytes);
    let page = read(&root, &rel("late.txt"), &ReadOptions::default()).unwrap();
    assert!(matches!(page.content, Content::Text { lossy: true, .. }));
}

#[test]
fn binary_files_should_come_back_as_raw_pages() {
    let (dir, root) = project();
    let bytes: Vec<u8> = (0..=255).cycle().take(1000).collect();
    write(dir.path(), "blob.bin", &bytes);
    let mut joined = Vec::new();
    let mut offset = 0;
    loop {
        let options = ReadOptions {
            offset,
            page_bytes: 300,
            ..ReadOptions::default()
        };
        let page = read(&root, &rel("blob.bin"), &options).unwrap();
        let Content::Binary(chunk) = page.content else {
            panic!("read as text");
        };
        assert!(chunk.len() <= 300);
        joined.extend_from_slice(&chunk);
        match page.next_offset {
            Some(n) => offset = n,
            None => break,
        }
    }
    assert_eq!(joined, bytes);

    // Windows-1251 text without a BOM is not guessed at.
    write(
        dir.path(),
        "cp1251.txt",
        &[0xEF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2],
    );
    let page = read(&root, &rel("cp1251.txt"), &ReadOptions::default()).unwrap();
    assert!(matches!(page.content, Content::Binary(_)));
}

#[test]
fn a_file_over_the_limit_should_be_refused() {
    let (dir, root) = project();
    write(dir.path(), "big.txt", &[b'x'; 100]);
    let options = ReadOptions {
        max_file_bytes: 99,
        ..ReadOptions::default()
    };
    assert!(matches!(
        read(&root, &rel("big.txt"), &options),
        Err(Error::TooLarge { len: 100, max: 99 })
    ));
}

#[test]
fn empty_files_and_offsets_past_the_end_should_give_empty_last_pages() {
    let (dir, root) = project();
    write(dir.path(), "empty.txt", b"");
    write(dir.path(), "short.txt", b"abc");
    let page = read(&root, &rel("empty.txt"), &ReadOptions::default()).unwrap();
    assert_eq!(page.next_offset, None);
    assert!(matches!(page.content, Content::Text { ref text, .. } if text.is_empty()));
    let options = ReadOptions {
        offset: 1_000,
        ..ReadOptions::default()
    };
    let page = read(&root, &rel("short.txt"), &options).unwrap();
    assert_eq!(page.next_offset, None);
}

#[test]
fn directories_the_root_and_missing_files_should_be_refused() {
    let (dir, root) = project();
    write(dir.path(), "sub/a.txt", b"");
    let o = ReadOptions::default();
    assert!(matches!(read(&root, &rel("sub"), &o), Err(Error::NotAFile)));
    assert!(matches!(read(&root, &rel(""), &o), Err(Error::NotAFile)));
    assert!(matches!(
        read(&root, &rel("nope.txt"), &o),
        Err(Error::NotFound)
    ));
}

#[test]
fn a_file_without_read_rights_should_say_denied() {
    let (dir, root) = project();
    write(dir.path(), "locked.txt", b"x");
    let _guard = deny(&dir.path().join("locked.txt"), "(R)");
    let result = read(&root, &rel("locked.txt"), &ReadOptions::default());
    assert!(matches!(result, Err(Error::Denied)), "{result:?}");
}

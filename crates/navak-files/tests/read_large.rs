//! 7.3: a 50 MB file is read page by page and never held in memory whole.
//!
//! Its own test binary: the counting allocator sees every thread of the process, so no
//! other test may run beside this one.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

mod common;

use std::fs::File;
use std::io::{BufWriter, Write as _};

use common::{project, rel};
use navak_files::{Content, MAX_PAGE_BYTES, ReadOptions, read};
use navak_win::heap;

#[global_allocator]
static ALLOC: heap::Counting = heap::Counting;

const SIZE: u64 = 50 * 1024 * 1024;

#[test]
fn a_50_mb_file_should_be_read_in_pages_with_bounded_memory() {
    let (dir, root) = project();
    let line = b"0123456789 abcdefghijklmnopqrstuvwxyz \xd0\xb6\xd1\x83\xd0\xba\n";
    let mut out = BufWriter::new(File::create(dir.path().join("big.log")).unwrap());
    let mut written = 0_u64;
    while written < SIZE {
        out.write_all(line).unwrap();
        written += line.len() as u64;
    }
    out.flush().unwrap();
    drop(out);

    let base = heap::reset_peak();
    let mut offset = 0;
    let mut pages = 0;
    let mut chars = 0_usize;
    loop {
        let options = ReadOptions {
            offset,
            page_bytes: MAX_PAGE_BYTES,
            ..ReadOptions::default()
        };
        let page = read(&root, &rel("big.log"), &options).unwrap();
        assert_eq!(page.len, written);
        let Content::Text { text, lossy, .. } = page.content else {
            panic!("read as binary");
        };
        assert!(!lossy);
        chars += text.chars().count();
        pages += 1;
        match page.next_offset {
            Some(next) => offset = next,
            None => break,
        }
    }
    let peak = heap::peak() - base;
    eprintln!("read {written} bytes in {pages} pages, peak heap {peak} bytes");

    let lines = written / line.len() as u64;
    let chars_per_line = std::str::from_utf8(line).unwrap().chars().count();
    assert_eq!(chars as u64, lines * chars_per_line as u64);
    assert!(pages >= 13, "{pages} pages");
    // One page and its text, not the file: well under the 50 MB a whole read would take.
    assert!(
        peak < 3 * MAX_PAGE_BYTES,
        "peak heap {peak} bytes while reading a {written}-byte file"
    );
}

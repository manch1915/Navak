//! What reading a transcript page costs the engine in memory, on a generated
//! transcript with the long lines real ones have: pictures in base64 and
//! tool outputs of megabytes next to many ordinary messages.
//!
//! The heap is counted by this binary's own allocator, so the numbers are the
//! engine's code paths (page read, reply encoding) and nothing else.

#![cfg(windows)]
#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use navak_agents::claude::transcript::read_page;
use navak_ipc::{DEFAULT_MAX_FRAME_BYTES, Reply, TranscriptPage, encode_response};
use navak_win::heap;

#[global_allocator]
static ALLOCATOR: heap::Counting = heap::Counting;

const MB: usize = 1024 * 1024;

/// A transcript of `lines` ordinary records with a picture of `picture`
/// bytes of base64 and a tool output of `output` bytes every so often.
fn write_transcript(path: &Path, lines: usize, picture: usize, output: usize) {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let base64 = "QUJD".repeat(picture / 4);
    let long_output = "x".repeat(output);
    let mut text = String::new();
    for i in 0..lines {
        text.clear();
        for word in 0..(200 + (i * 37) % 900) {
            let _ = write!(text, "word{word} ");
        }
        let line = match i % 400 {
            100 => format!(
                r#"{{"type":"user","uuid":"p{i}","timestamp":"2026-01-02T03:04:05.000Z","message":{{"role":"user","content":[{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{base64}"}}}},{{"type":"text","text":"look"}}]}}}}"#
            ),
            300 => format!(
                r#"{{"type":"user","uuid":"r{i}","timestamp":"2026-01-02T03:04:05.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_{i}","content":[{{"type":"text","text":"{long_output}"}}]}}]}}}}"#
            ),
            n if n % 2 == 0 => format!(
                r#"{{"type":"user","uuid":"u{i}","timestamp":"2026-01-02T03:04:05.000Z","message":{{"role":"user","content":"{text}"}}}}"#
            ),
            _ => format!(
                r#"{{"type":"assistant","uuid":"a{i}","timestamp":"2026-01-02T03:04:05.000Z","message":{{"role":"assistant","content":[{{"type":"text","text":"{text}"}}]}}}}"#
            ),
        };
        file.write_all(line.as_bytes()).unwrap();
        file.write_all(b"\n").unwrap();
    }
    file.flush().unwrap();
}

/// The most heap one page request took above what was live before it, over
/// every page of the transcript from the newest back, as the engine answers
/// `sessions.transcript`: the page read, then the reply encoded as a frame.
fn worst_page(path: &Path, limit: usize) -> usize {
    let mut before = None;
    let mut worst = 0;
    loop {
        let start = heap::reset_peak();
        let page = read_page(path, before, limit).unwrap();
        before = page.before;
        let reply = Reply::Transcript(TranscriptPage {
            items: page.items,
            next_cursor: before.map(|offset| offset.to_string()),
            live: None,
        });
        let line = encode_response(1, reply, DEFAULT_MAX_FRAME_BYTES);
        assert!(!line.is_empty());
        drop(line);
        worst = worst.max(heap::peak().saturating_sub(start));
        if before.is_none() {
            return worst;
        }
    }
}

/// Engine 30 MB with a feed open: about 14 MB is the engine at rest, so one
/// page may take at most this much on top.
const PAGE_BUDGET: usize = 10 * MB;

#[test]
fn a_page_of_a_transcript_with_long_lines_should_stay_inside_the_budget() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.jsonl");
    write_transcript(&path, 2400, 4 * MB, 3 * MB);

    let worst = worst_page(&path, 200);

    println!("worst page: {:.1} MB", worst as f64 / MB as f64);
    assert!(
        worst <= PAGE_BUDGET,
        "one page took {:.1} MB of heap, over {} MB",
        worst as f64 / MB as f64,
        PAGE_BUDGET / MB
    );
}

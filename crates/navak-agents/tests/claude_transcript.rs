//! Reading a Claude Code transcript as a feed, on a synthetic transcript with
//! the shapes CLI 2.1.302 writes (`fixtures/claude/transcript/make_session.py`).

// Helpers outside `#[test]` functions fail the test by panicking.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use navak_agents::claude::transcript::{self, TranscriptPage};
use navak_core::event::{AgentEvent, ContentBlock, FeedItem};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude/transcript/session.jsonl")
}

fn whole() -> Vec<FeedItem> {
    match transcript::read_page(&fixture(), None, 1000) {
        Ok(page) => page.items,
        Err(err) => panic!("cannot read the fixture: {err}"),
    }
}

fn kind(event: &AgentEvent) -> String {
    serde_json::to_value(event).unwrap()["kind"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn records_should_become_the_feed_in_order() {
    let kinds: Vec<String> = whole().iter().map(|item| kind(&item.event)).collect();
    assert_eq!(
        kinds,
        [
            "user_message",
            "assistant_message",
            "assistant_message",
            "tool_result",
            "assistant_message",
            "tool_result",
            "assistant_message",
            "turn_completed",
            "context_compacted",
            "user_message",
        ]
    );
}

#[test]
fn the_user_message_should_carry_its_text_picture_and_time() {
    let items = whole();
    let AgentEvent::UserMessage {
        id, text, images, ..
    } = &items[0].event
    else {
        panic!("first item is {:?}", items[0].event);
    };
    assert_eq!(text, "Why does the build fail? Screenshot attached.");
    assert_eq!(id.as_deref(), Some("10000000-0000-4000-8000-000000000003"));
    assert_eq!(
        (
            images.len(),
            images[0].width,
            images[0].height,
            images[0].bytes
        ),
        (1, Some(3), Some(2), 74)
    );
    assert_eq!(items[0].at, Some(1_767_323_042_000));
}

#[test]
fn messages_should_carry_the_tokens_of_their_request() {
    let items = whole();
    let AgentEvent::AssistantMessage { usage, blocks, .. } = &items[6].event else {
        panic!("item 6 is {:?}", items[6].event);
    };
    let usage = usage.unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens,
            usage.output_tokens
        ),
        (2, 9300, 120, 25)
    );
    assert_eq!(usage.context_tokens(), 9422);
    assert!(matches!(&blocks[0], ContentBlock::Text { text } if text.starts_with("The variable")));
}

#[test]
fn a_long_tool_output_should_be_cut_and_the_whole_found_again() {
    let items = whole();
    let AgentEvent::ToolResult {
        tool_use_id,
        content,
        truncated,
        is_error,
        ..
    } = &items[3].event
    else {
        panic!("item 3 is {:?}", items[3].event);
    };
    let cut = truncated.unwrap();
    assert!(*is_error);
    assert_eq!(content.len(), 16 * 1024);
    assert!(content.ends_with("aborting due to 1 previous error"));
    let whole = transcript::find_tool_output(&fixture(), tool_use_id)
        .unwrap()
        .unwrap();
    assert_eq!(whole.content.len() as u64, cut.total_bytes);
    assert_eq!(
        &whole.content[..cut.head_bytes as usize],
        &content[..cut.head_bytes as usize]
    );
}

#[test]
fn pictures_of_tool_results_should_be_found_by_their_reference() {
    let items = whole();
    let AgentEvent::ToolResult {
        images, content, ..
    } = &items[5].event
    else {
        panic!("item 5 is {:?}", items[5].event);
    };
    assert_eq!(content, "captured");
    let data = transcript::find_image(&fixture(), &images[0].id)
        .unwrap()
        .unwrap();
    assert_eq!(data.media_type, "image/png");
    assert!(data.base64.starts_with("iVBORw0KGgo"));
    let pasted = match &items[0].event {
        AgentEvent::UserMessage { images, .. } => images[0].id.clone(),
        other => panic!("first item is {other:?}"),
    };
    assert!(
        transcript::find_image(&fixture(), &pasted)
            .unwrap()
            .is_some()
    );
}

#[test]
fn the_turn_marker_should_become_a_completed_turn_with_its_duration() {
    let items = whole();
    let AgentEvent::TurnCompleted(summary) = &items[7].event else {
        panic!("item 7 is {:?}", items[7].event);
    };
    assert_eq!(summary.duration_ms, 12_200);
    assert_eq!(
        summary.session_id.as_deref(),
        Some("0b8f3c1e-2a4d-4e5f-8a6b-7c8d9e0f1a2b")
    );
}

#[test]
fn small_pages_should_cover_the_fixture_exactly_once() {
    let mut keys = Vec::new();
    let mut before = None;
    loop {
        let page: TranscriptPage = transcript::read_page(&fixture(), before, 2).unwrap();
        let mut older: Vec<String> = page
            .items
            .iter()
            .map(|item| format!("{:?}", item.event.item_key()))
            .collect();
        older.extend(keys);
        keys = older;
        match page.before {
            Some(offset) => before = Some(offset),
            None => break,
        }
    }
    let all: Vec<String> = whole()
        .iter()
        .map(|item| format!("{:?}", item.event.item_key()))
        .collect();
    assert_eq!(keys, all);
}

/// A synthetic transcript of `messages` user messages, each answered by a
/// thinking block, a tool call, a 2 KB tool result and a text answer, with
/// the internal records Claude Code writes between them.
fn synthetic(messages: usize) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    let mut out = std::io::BufWriter::new(file.as_file_mut());
    let output = "output line of a command\n".repeat(80);
    for n in 0..messages {
        let ts = "2026-01-02T03:04:05.000Z";
        let lines = [
            serde_json::json!({"type":"attachment","uuid":format!("a{n}"),"timestamp":ts,"attachment":{"type":"hook_success","content":"x".repeat(300)}}),
            serde_json::json!({"type":"user","uuid":format!("u{n}"),"timestamp":ts,"message":{"role":"user","content":format!("Question number {n}: what does this function do?")}}),
            serde_json::json!({"type":"assistant","uuid":format!("t{n}"),"timestamp":ts,"message":{"id":format!("msg{n}"),"content":[{"type":"thinking","thinking":"Reasoning ".repeat(40),"signature":"s".repeat(400)}],"usage":{"input_tokens":2,"output_tokens":300,"cache_read_input_tokens":40000}}}),
            serde_json::json!({"type":"assistant","uuid":format!("c{n}"),"timestamp":ts,"message":{"id":format!("msg{n}"),"content":[{"type":"tool_use","id":format!("toolu_{n}"),"name":"Read","input":{"file_path":"src/lib.rs"}}],"usage":{"input_tokens":2,"output_tokens":300,"cache_read_input_tokens":40000}}}),
            serde_json::json!({"type":"user","uuid":format!("r{n}"),"timestamp":ts,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":format!("toolu_{n}"),"content":output}]}}),
            serde_json::json!({"type":"assistant","uuid":format!("x{n}"),"timestamp":ts,"message":{"id":format!("msg{n}b"),"content":[{"type":"text","text":"It parses the configuration and returns the defaults. ".repeat(6)}],"usage":{"input_tokens":2,"output_tokens":120,"cache_read_input_tokens":42000}}}),
        ];
        for line in lines {
            writeln!(out, "{line}").unwrap();
        }
    }
    drop(out);
    file
}

/// Timings for `docs/DECISIONS.md`: `cargo test --release -p navak-agents
/// --test claude_transcript -- --ignored --nocapture`.
#[test]
#[ignore = "measurement; prints timings"]
fn measure_reading_a_transcript_of_ten_thousand_messages() {
    let file = synthetic(10_000);
    let size = file.as_file().metadata().unwrap().len();

    let started = Instant::now();
    let last = transcript::read_page(file.path(), None, 200).unwrap();
    let last_page = started.elapsed();

    let started = Instant::now();
    let mut items = last.items.len();
    let mut pages = 1;
    let mut before = last.before;
    while let Some(offset) = before {
        let page = transcript::read_page(file.path(), Some(offset), 200).unwrap();
        items += page.items.len();
        pages += 1;
        before = page.before;
    }
    let rest = started.elapsed();

    println!(
        "transcript {:.1} MB, 10 000 user messages, {} feed items: last page of 200 in {:.1} ms; every page ({pages}) in {:.0} ms",
        size as f64 / 1_048_576.0,
        items,
        last_page.as_secs_f64() * 1000.0,
        (last_page + rest).as_secs_f64() * 1000.0
    );
    assert_eq!(items, 50_000);
}

/// Where the long-record measurement keeps its transcript between its two
/// steps, so that writing it does not count in the reader's peak.
fn long_records_path() -> PathBuf {
    std::env::temp_dir().join("navak-transcript-long-records.jsonl")
}

fn long_record(n: usize, text_bytes: usize) -> String {
    serde_json::json!({
        "type": "assistant", "uuid": format!("x{n}"), "timestamp": "2026-01-02T03:04:05.000Z",
        "message": {"content": [{"type": "text", "text": "a".repeat(text_bytes)}]},
    })
    .to_string()
}

/// Step one of the peak-memory measurement: about 45 MB of ordinary records
/// with records of 15, 30 and 60 MB near the end.
#[test]
#[ignore = "measurement; writes the file for measure_peak_memory_of_reading_long_records"]
fn measure_write_long_records() {
    let file = std::fs::File::create(long_records_path()).unwrap();
    let mut out = std::io::BufWriter::new(file);
    let question = "Question: what does this function do? ".repeat(4);
    let output = "output line of a command\n".repeat(80);
    for n in 0..10_000 {
        writeln!(
            out,
            "{}",
            serde_json::json!({"type":"user","uuid":format!("u{n}"),"message":{"content":question}})
        )
        .unwrap();
        writeln!(out, "{}", serde_json::json!({"type":"user","uuid":format!("r{n}"),"message":{"content":[{"type":"tool_result","tool_use_id":format!("t{n}"),"content":output}]}})).unwrap();
        writeln!(out, "{}", long_record(n, 2000)).unwrap();
        if n == 9_990 {
            for (k, mb) in [15, 30, 60].into_iter().enumerate() {
                writeln!(out, "{}", long_record(1_000_000 + k, mb * 1024 * 1024)).unwrap();
            }
        }
    }
}

/// The process's peak working set so far, in MB, as Windows reports it.
#[cfg(windows)]
fn peak_working_set_mb() -> f64 {
    let script = format!("(Get-Process -Id {}).PeakWorkingSet64", std::process::id());
    let out = navak_win::spawn::command("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<f64>()
        .unwrap()
        / 1_048_576.0
}

/// Step two: peak working set of reading the newest page, then every page,
/// of the file step one wrote. `cargo test --release -p navak-agents --test
/// claude_transcript measure_ -- --ignored --nocapture --test-threads 1`.
#[test]
#[cfg(windows)]
#[ignore = "measurement; prints peak memory"]
fn measure_peak_memory_of_reading_long_records() {
    let path = long_records_path();
    let Ok(meta) = std::fs::metadata(&path) else {
        eprintln!("run measure_write_long_records first");
        return;
    };
    let before = peak_working_set_mb();
    let newest = transcript::read_page(&path, None, 200).unwrap();
    let after_newest = peak_working_set_mb();
    drop(newest);
    let mut pages = 1;
    let mut cursor = transcript::read_page(&path, None, 200).unwrap().before;
    while let Some(offset) = cursor {
        cursor = transcript::read_page(&path, Some(offset), 200)
            .unwrap()
            .before;
        pages += 1;
    }
    let after_all = peak_working_set_mb();
    println!(
        "transcript {:.1} MB with records of 15, 30 and 60 MB: peak working set {before:.1} MB before, {after_newest:.1} MB after the newest page, {after_all:.1} MB after all {pages} pages",
        meta.len() as f64 / 1_048_576.0
    );
}

//! Timing on about 20 MB of synthetic text. Prints numbers, asserts no threshold.
//! Run: `cargo test -p navak-search --release --test bench -- --ignored --nocapture`.

#![allow(clippy::unwrap_used, reason = "test helpers")]

use std::time::Instant;

use navak_redact::{KnownSecrets, Lang, Redactor, Rules};
use navak_search::{Event, PreparedSession, Query, Role, SearchIndex, SessionMeta, WriterOptions};

const TARGET_BYTES: usize = 20 * 1024 * 1024;

/// Names and sizes of immutable Tantivy segment files, excluding locks and metadata.
fn segment_files(path: &std::path::Path) -> std::collections::BTreeMap<String, u64> {
    std::fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().unwrap();
            let stem = name.split('.').next()?;
            (stem.len() == 32 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| (name, entry.metadata().unwrap().len()))
        })
        .collect()
}

#[test]
#[ignore = "timing run; see the file header"]
fn remask_clean_and_one_dirty_segment() {
    const PER_SEGMENT: u64 = 2_000;
    const SEGMENTS: u64 = 4;
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let index = SearchIndex::open_or_create(&base).unwrap();
    let redactor = Redactor::new(Rules::builtin().unwrap(), KnownSecrets::new(), Lang::En);
    let options = WriterOptions {
        memory_budget: 15_000_000,
        threads: 1,
    };
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut bytes = 0;
    for segment in 0..SEGMENTS {
        let session = SessionMeta {
            session: format!("fixture-{segment}"),
            agent: "codex".into(),
            project: "sample".into(),
        };
        let events = (0..PER_SEGMENT).map(|position| {
            let mut text = sentence(&mut rng, 36);
            if segment + 1 == SEGMENTS && position == PER_SEGMENT / 2 {
                text.push_str(" latercredentialfixture");
            }
            bytes += text.len();
            Event {
                position,
                time: 0,
                role: Role::User,
                tool: None,
                text,
            }
        });
        let mut writer = index.writer(options).unwrap();
        writer
            .append_session(&PreparedSession::new(session, events, &redactor))
            .unwrap();
        writer.finish().unwrap();
    }
    drop(index);
    let old = segment_files(&base);
    let size: u64 = old.values().sum();
    let segments = old.keys().filter(|name| name.ends_with(".store")).count();
    assert_eq!(segments as u64, SEGMENTS);
    println!(
        "source_text_bytes={bytes} segment_bytes={size} segments={segments} documents={}",
        SEGMENTS * PER_SEGMENT
    );
    for trial in 0..3 {
        for (case, value) in [
            ("clean", "absentcredentialfixture"),
            ("one-dirty", "latercredentialfixture"),
        ] {
            let dir = tempfile::tempdir_in(root.path()).unwrap();
            for entry in std::fs::read_dir(&base).unwrap() {
                let entry = entry.unwrap();
                std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
            }
            let index = SearchIndex::open_or_create(dir.path()).unwrap();
            let before = index.committed_opstamp().unwrap();
            let known = KnownSecrets::from_values([value]);
            let start = Instant::now();
            let work = index.remask_text(options, &known, Lang::En, 17).unwrap();
            index.collect_obsolete_files(options).unwrap();
            let elapsed = start.elapsed();
            let after = segment_files(dir.path());
            let new_bytes: u64 = after
                .iter()
                .filter(|(name, _)| !old.contains_key(*name))
                .map(|(_, size)| size)
                .sum();
            let retained = after
                .keys()
                .filter(|name| name.ends_with(".store") && old.contains_key(*name))
                .count();
            println!(
                "trial={trial} case={case} elapsed_ms={:.2} retained_segments={retained} new_segment_bytes={new_bytes} changed_commit={} work={work:?}",
                elapsed.as_secs_f64() * 1000.0,
                before != index.committed_opstamp().unwrap()
            );
            assert!(index.search(&Query::new(value)).unwrap().hits.is_empty());
            assert_eq!(index.num_docs().unwrap(), PER_SEGMENT * SEGMENTS);
        }
    }
}

const RU: &[&str] = &[
    "ошибка",
    "ошибки",
    "ошибкой",
    "сборка",
    "сборке",
    "сборкой",
    "проверка",
    "проверки",
    "файл",
    "файла",
    "файлом",
    "работает",
    "поиск",
    "индекс",
    "сессия",
    "сессии",
    "движок",
    "окно",
    "запрос",
    "конфигурация",
    "конфигурации",
    "не",
    "и",
    "в",
    "на",
    "с",
    "это",
];
const EN: &[&str] = &[
    "error",
    "errors",
    "build",
    "test",
    "tests",
    "failed",
    "passed",
    "file",
    "index",
    "session",
    "query",
    "the",
    "a",
    "in",
    "of",
    "warning",
    "permission",
    "denied",
    "cargo",
];
const IDENTS: &[&str] = &[
    "parse_transcript_line",
    "SessionManager",
    "HistoryWriter",
    "crates/navak-store/src/lib.rs",
    "src/main.rs",
    "read_to_string",
    "TokenStream",
    "open_or_create",
];

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[(self.next() % xs.len() as u64) as usize]
    }
}

fn sentence(rng: &mut Rng, words: usize) -> String {
    let mut s = String::new();
    for _ in 0..words {
        let w = match rng.next() % 10 {
            0 => rng.pick(IDENTS).to_owned(),
            1 => format!("w{}", rng.next() % 50_000),
            2..=5 => rng.pick(RU).to_owned(),
            _ => rng.pick(EN).to_owned(),
        };
        s.push_str(&w);
        s.push(' ');
    }
    s
}

#[test]
#[ignore = "timing run; see the file header"]
fn index_and_query_20mb() {
    let dir = tempfile::tempdir().unwrap();
    let index = SearchIndex::open_or_create(dir.path()).unwrap();
    let redactor = Redactor::new(Rules::builtin().unwrap(), KnownSecrets::new(), Lang::En);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);

    let mut sessions = Vec::new();
    let mut bytes = 0;
    let mut n = 0u64;
    while bytes < TARGET_BYTES {
        let mut evs = Vec::new();
        for pos in 0..60u64 {
            let role = match pos % 4 {
                0 => Role::User,
                1 => Role::Assistant,
                2 => Role::ToolCall,
                _ => Role::ToolOutput,
            };
            let len = if role == Role::ToolOutput { 800 } else { 40 };
            let text = sentence(&mut rng, len);
            bytes += text.len();
            evs.push(Event {
                position: pos,
                time: 1_760_000_000 + (n * 3600) as i64,
                role,
                tool: matches!(role, Role::ToolCall | Role::ToolOutput).then(|| "Bash".to_owned()),
                text,
            });
        }
        let meta = SessionMeta {
            session: format!("s{n}"),
            agent: "claude".into(),
            project: format!("p{}", n % 7),
        };
        sessions.push((meta, evs));
        n += 1;
    }

    let t = Instant::now();
    let prepared: Vec<PreparedSession> = sessions
        .into_iter()
        .map(|(m, e)| PreparedSession::new(m, e, &redactor))
        .collect();
    let prepare = t.elapsed();
    let indexed: usize = prepared.iter().map(|p| p.len()).sum();

    let t = Instant::now();
    let mut w = index.writer(WriterOptions::default()).unwrap();
    for p in &prepared {
        w.replace_session(p).unwrap();
    }
    w.finish().unwrap();
    let write = t.elapsed();

    let size: u64 = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    println!(
        "generated {:.1} MB, {} sessions, {} docs; redact+cap {:.2} s; index+merge {:.2} s; index {:.1} MB",
        bytes as f64 / 1e6,
        n,
        indexed,
        prepare.as_secs_f64(),
        write.as_secs_f64(),
        size as f64 / 1e6
    );

    let t = Instant::now();
    let mut w = index.writer(WriterOptions::default()).unwrap();
    w.replace_session(&prepared[0]).unwrap();
    w.commit().unwrap();
    drop(w);
    println!(
        "reindex one session + commit: {:.1} ms",
        t.elapsed().as_secs_f64() * 1e3
    );

    for text in [
        "ошибкой",
        "\"permission denied\"",
        "parse_transcript_line",
        "Manager",
        "crates/navak-store/src/lib.rs",
        "конфиг*",
        "error test",
    ] {
        let mut q = Query::new(text);
        q.project = (text == "ошибкой").then(|| "p3".to_owned());
        index.search(&q).unwrap();
        let t = Instant::now();
        let reps = 20;
        let mut total = 0;
        for _ in 0..reps {
            total = index.search(&q).unwrap().total;
        }
        println!(
            "query {text:<32} {:>8.2} ms/search (warm, with excerpts), {total} hits",
            t.elapsed().as_secs_f64() * 1e3 / reps as f64
        );
    }
}

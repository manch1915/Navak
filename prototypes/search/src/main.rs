//! Search prototype: tantivy against SQLite FTS5 on agent history.
//!
//! Usage:
//!   search-proto gen OUT.jsonl MB [SEED]           synthetic corpus of about MB megabytes of text
//!   search-proto build ENGINE SRC INDEX [--real] [--tool-cap BYTES]
//!                                                  index a corpus file (or, with --real, a folder of
//!                                                  Claude Code transcripts, read only)
//!   search-proto bench ENGINE INDEX [--procs N] [--warm N] [--no-copy]
//!                                                  query latency: cold (fresh process on an unbuffered
//!                                                  copy of the index) and warm
//!   search-proto append ENGINE INDEX [REPS]        time to add one new session
//!   search-proto quality                           which forms and identifiers each engine finds
//!
//! ENGINE: tantivy (Russian stemmer and stop words), tantivy-nostop, fts (unicode61), fts-tri (trigram).
//! Only numbers are printed: no texts, paths or session names from the data.

mod corpus;
mod doc;
mod fts;
mod mem;
mod query;
mod tan;

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use doc::{Doc, days_from_civil};
use query::anyhow_lite::Result;
use query::{Engine, Search, Text};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tantivy(tan::Analyzer),
    Fts(fts::Tok),
}

fn kind(s: &str) -> Result<Kind> {
    Ok(match s {
        "tantivy" => Kind::Tantivy(tan::Analyzer::RuStemStop),
        "tantivy-nostop" => Kind::Tantivy(tan::Analyzer::RuStem),
        "fts" => Kind::Fts(fts::Tok::Unicode61),
        "fts-tri" => Kind::Fts(fts::Tok::Trigram),
        other => return Err(format!("unknown engine {other}").into()),
    })
}

fn fts_file(index: &Path) -> PathBuf {
    index.join("fts.db")
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("gen") => gen_cmd(&args[1..]),
        Some("build") => build_cmd(&args[1..]),
        Some("bench") => bench_cmd(&args[1..]),
        Some("cold-once") => cold_once(&args[1..]),
        Some("append") => append_cmd(&args[1..]),
        Some("quality") => quality_cmd(),
        _ => {
            eprintln!("see the module docs in src/main.rs for usage");
            std::process::exit(2);
        }
    }
}

fn gen_cmd(a: &[String]) -> Result<()> {
    let out = PathBuf::from(a.first().ok_or("OUT")?);
    let mb: f64 = a.get(1).ok_or("MB")?.parse()?;
    let seed: u64 = a.get(2).map_or(Ok(1), |s| s.parse())?;
    let target = (mb * 1_000_000.0) as u64;
    let mut g = corpus::Gen::new(seed);
    let mut w = BufWriter::with_capacity(1 << 20, std::fs::File::create(&out)?);
    let (mut bytes, mut docs, mut sessions) = (0u64, 0u64, 0u64);
    let t = Instant::now();
    let mut err: Option<std::io::Error> = None;
    while bytes < target {
        g.session(|d| {
            bytes += d.text.len() as u64;
            docs += 1;
            if let Err(e) = serde_json::to_writer(&mut w, &d)
                .map_err(std::io::Error::from)
                .and_then(|_| w.write_all(b"\n"))
            {
                err = Some(e);
            }
        });
        sessions += 1;
        if let Some(e) = err.take() {
            return Err(e.into());
        }
    }
    w.flush()?;
    println!(
        "{{\"text_mb\":{:.1},\"docs\":{docs},\"sessions\":{sessions},\"file_mb\":{:.1},\"secs\":{:.1}}}",
        bytes as f64 / 1e6,
        mem::disk_size(&out) as f64 / 1e6,
        t.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Feeds every record of the source to `f`.
fn for_each_doc(
    src: &Path,
    real: bool,
    cap: Option<usize>,
    mut f: impl FnMut(Doc) -> Result<()>,
) -> Result<()> {
    let mut err: Option<query::anyhow_lite::Error> = None;
    let mut sink = |mut d: Doc| {
        if err.is_some() {
            return;
        }
        if let Some(c) = cap
            && d.role == "tool_result"
            && d.text.len() > c
        {
            let mut cut = c;
            while !d.text.is_char_boundary(cut) {
                cut -= 1;
            }
            d.text.truncate(cut);
        }
        if let Err(e) = f(d) {
            err = Some(e);
        }
    };
    if real {
        for p in doc::transcript_files(src) {
            doc::read_transcript(&p, &mut sink)?;
        }
    } else {
        doc::read_corpus(src, &mut sink)?;
    }
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn build_cmd(a: &[String]) -> Result<()> {
    let k = kind(a.first().ok_or("ENGINE")?)?;
    let src = PathBuf::from(a.get(1).ok_or("SRC")?);
    let index = PathBuf::from(a.get(2).ok_or("INDEX")?);
    let real = a.iter().any(|x| x == "--real");
    let cap: Option<usize> = flag(a, "--tool-cap").map(|s| s.parse()).transpose()?;
    let threads: usize = flag(a, "--threads").map_or(Ok(2), |s| s.parse())?;
    let budget_mb: usize = flag(a, "--budget-mb").map_or(Ok(128), |s| s.parse())?;
    if index.exists() {
        return Err("index folder already exists".into());
    }
    let t = Instant::now();
    let (mut docs, mut bytes) = (0u64, 0u64);
    match k {
        Kind::Tantivy(an) => {
            let mut b = tan::Builder::create(&index, an, threads, budget_mb * 1_000_000)?;
            for_each_doc(&src, real, cap, |d| {
                docs += 1;
                bytes += d.text.len() as u64;
                b.add(&d).map(|_| ())
            })?;
            b.finish()?;
        }
        Kind::Fts(tok) => {
            let mut b = fts::Builder::create(&fts_file(&index), tok)?;
            for_each_doc(&src, real, cap, |d| {
                docs += 1;
                bytes += d.text.len() as u64;
                b.add(&d).map(|_| ())
            })?;
            b.finish()?;
        }
    }
    let secs = t.elapsed().as_secs_f64();
    let (ws, private) = mem::peak();
    println!(
        "{{\"docs\":{docs},\"text_mb\":{:.1},\"secs\":{secs:.1},\"mb_per_s\":{:.1},\"peak_ws_mb\":{:.0},\"peak_private_mb\":{:.0},\"index_mb\":{:.1}}}",
        bytes as f64 / 1e6,
        bytes as f64 / 1e6 / secs,
        ws as f64 / 1e6,
        private as f64 / 1e6,
        mem::disk_size(&index) as f64 / 1e6
    );
    Ok(())
}

fn open_engine(k: Kind, index: &Path) -> Result<Box<dyn Engine>> {
    Ok(match k {
        Kind::Tantivy(an) => Box::new(tan::Reader::open(index, an)?),
        Kind::Fts(tok) => Box::new(fts::Reader::open(&fts_file(index), tok)?),
    })
}

/// The benchmark searches. On the synthetic corpus the project and dates are
/// known; on real history `--real` picks the project from the data, and the
/// window is the last 90 days.
fn searches(project: &str, now: i64) -> Vec<Search> {
    let mut v = vec![
        Search::new("слово: ошибка", Text::Word("ошибка".into())),
        Search::new("слово: сборкой", Text::Word("сборкой".into())),
        Search::new(
            "фраза: файл не найден",
            Text::Phrase("файл не найден".into()),
        ),
        Search::new(
            "фраза: permission denied",
            Text::Phrase("permission denied".into()),
        ),
        Search::new("префикс: конфиг*", Text::Prefix("конфиг".into())),
        Search::new("префикс: deseria*", Text::Prefix("deseria".into())),
        Search::new(
            "два частых слова: error test",
            Text::All("error test".into()),
        ),
        Search::new(
            "snake_case: parse_transcript_line",
            Text::Ident("parse_transcript_line".into()),
        ),
        Search::new(
            "CamelCase: SessionManager",
            Text::Ident("SessionManager".into()),
        ),
        Search::new(
            "путь: crates/navak-store/src/lib.rs",
            Text::Ident("crates/navak-store/src/lib.rs".into()),
        ),
    ];
    let mut s = Search::new("проверка + проект + 90 дней", Text::Word("проверка".into()));
    s.project = Some(project.to_owned());
    s.ts_range = Some((now - 90 * 86_400, now));
    v.push(s);
    let mut s = Search::new("cargo + инструмент Bash", Text::Word("cargo".into()));
    s.tool = Some("Bash".into());
    v.push(s);
    v
}

fn synthetic_searches() -> Vec<Search> {
    searches("C:\\Projects\\delta", days_from_civil(2026, 12, 1) * 86_400)
}

/// The project with the most records, for the filter query on real history.
/// It is passed to child processes through the environment and never printed.
fn busiest_project(k: Kind, index: &Path) -> Result<String> {
    Ok(match k {
        Kind::Tantivy(an) => tan::Reader::open(index, an)?.busiest_project()?,
        Kind::Fts(tok) => fts::Reader::open(&fts_file(index), tok)?.busiest_project()?,
    })
}

const PROJECT_ENV: &str = "SEARCH_PROTO_PROJECT";

fn real_searches() -> Vec<Search> {
    let project = std::env::var(PROJECT_ENV).unwrap_or_default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    searches(&project, now)
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(f64::total_cmp);
    let i = ((p * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1;
    v[i]
}

/// One fresh process: open the index, run each search once, print timings.
fn cold_once(a: &[String]) -> Result<()> {
    let k = kind(a.first().ok_or("ENGINE")?)?;
    let index = PathBuf::from(a.get(1).ok_or("INDEX")?);
    let real = a.iter().any(|x| x == "--real");
    let t = Instant::now();
    let mut e = open_engine(k, &index)?;
    let open = ms(t);
    let mut times = Vec::new();
    for s in if real {
        real_searches()
    } else {
        synthetic_searches()
    } {
        let t = Instant::now();
        let hits = e.search(&s)?;
        times.push((ms(t), hits.len()));
    }
    let list: Vec<String> = times.iter().map(|(t, n)| format!("[{t:.3},{n}]")).collect();
    println!("{{\"open_ms\":{open:.2},\"q\":[{}]}}", list.join(","));
    Ok(())
}

fn bench_cmd(a: &[String]) -> Result<()> {
    let engine = a.first().ok_or("ENGINE")?.clone();
    let k = kind(&engine)?;
    let index = PathBuf::from(a.get(1).ok_or("INDEX")?);
    let real = a.iter().any(|x| x == "--real");
    let procs: usize = flag(a, "--procs").map_or(Ok(5), |s| s.parse())?;
    let warm: usize = flag(a, "--warm").map_or(Ok(30), |s| s.parse())?;
    let copy = !a.iter().any(|x| x == "--no-copy");
    if real {
        // SAFETY of set_var: single-threaded here, before any child or worker starts.
        let p = busiest_project(k, &index)?;
        unsafe { std::env::set_var(PROJECT_ENV, p) };
    }
    let list = if real {
        real_searches()
    } else {
        synthetic_searches()
    };
    let exe = std::env::current_exe()?;

    let mut cold: Vec<Vec<f64>> = vec![Vec::new(); list.len()];
    let mut opens = Vec::new();
    for i in 0..procs {
        // An unbuffered copy (robocopy /J) is not in the file cache, so the
        // child reads the index from disk, as after a reboot.
        let target = if copy {
            let dst = index.with_extension(format!("cold{i}"));
            let st = std::process::Command::new("robocopy")
                .arg(&index)
                .arg(&dst)
                .args(["/E", "/J", "/NJH", "/NJS", "/NFL", "/NDL", "/NP"])
                .stdout(std::process::Stdio::null())
                .status()?;
            if st.code().unwrap_or(16) >= 8 {
                return Err("robocopy failed".into());
            }
            dst
        } else {
            index.clone()
        };
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("cold-once").arg(&engine).arg(&target);
        if real {
            cmd.arg("--real");
        }
        let out = cmd.output()?;
        if copy {
            std::fs::remove_dir_all(&target)?;
        }
        if !out.status.success() {
            return Err(format!("child failed: {}", String::from_utf8_lossy(&out.stderr)).into());
        }
        let v: serde_json::Value = serde_json::from_slice(&out.stdout)?;
        opens.push(v["open_ms"].as_f64().unwrap_or(f64::NAN));
        for (j, q) in v["q"].as_array().ok_or("q")?.iter().enumerate() {
            cold[j].push(q[0].as_f64().unwrap_or(f64::NAN));
        }
    }

    let mut e = open_engine(k, &index)?;
    // One pass to warm the cache, then the measured passes.
    let mut hits = Vec::new();
    for s in &list {
        hits.push(e.search(s)?.len());
    }
    let mut warm_t: Vec<Vec<f64>> = vec![Vec::new(); list.len()];
    for _ in 0..warm {
        for (j, s) in list.iter().enumerate() {
            let t = Instant::now();
            e.search(s)?;
            warm_t[j].push(ms(t));
        }
    }
    println!(
        "open_ms cold p50 {:.1} max {:.1}",
        pct(&mut opens.clone(), 0.5),
        pct(&mut opens, 1.0)
    );
    println!(
        "| запрос | найдено (до 20) | холодный p50, мс | холодный p95, мс | тёплый p50, мс | тёплый p95, мс |"
    );
    println!("|---|---|---|---|---|---|");
    let (mut all_cold, mut all_warm) = (Vec::new(), Vec::new());
    for (j, s) in list.iter().enumerate() {
        all_cold.extend(cold[j].iter().copied());
        all_warm.extend(warm_t[j].iter().copied());
        println!(
            "| {} | {} | {:.2} | {:.2} | {:.2} | {:.2} |",
            s.name,
            hits[j],
            pct(&mut cold[j], 0.5),
            pct(&mut cold[j], 0.95),
            pct(&mut warm_t[j], 0.5),
            pct(&mut warm_t[j], 0.95)
        );
    }
    println!(
        "| все запросы | | {:.2} | {:.2} | {:.2} | {:.2} |",
        pct(&mut all_cold.clone(), 0.5),
        pct(&mut all_cold, 0.95),
        pct(&mut all_warm.clone(), 0.5),
        pct(&mut all_warm, 0.95)
    );
    Ok(())
}

fn append_cmd(a: &[String]) -> Result<()> {
    let k = kind(a.first().ok_or("ENGINE")?)?;
    let index = PathBuf::from(a.get(1).ok_or("INDEX")?);
    let reps: usize = a.get(2).map_or(Ok(5), |s| s.parse())?;
    let mut times = Vec::new();
    let (mut docs, mut bytes) = (0usize, 0usize);
    for r in 0..reps {
        let mut session = Vec::new();
        let mut g = corpus::Gen::new(10_000 + r as u64);
        g.session(|d| session.push(d));
        docs += session.len();
        bytes += session.iter().map(|d| d.text.len()).sum::<usize>();
        let t = Instant::now();
        match k {
            Kind::Tantivy(an) => {
                let reader = tan::Reader::open(&index, an)?;
                let base = reader.num_docs() + 1_000_000_000;
                let t = Instant::now();
                let mut b = tan::Builder::open(&index, an, base)?;
                for d in &session {
                    b.add(d)?;
                }
                b.commit()?;
                reader.reload()?;
                times.push(ms(t));
                drop(b);
            }
            Kind::Fts(_) => {
                let mut b = fts::Builder::open(&fts_file(&index))?;
                for d in &session {
                    b.add(d)?;
                }
                b.commit()?;
                times.push(ms(t));
            }
        }
    }
    println!(
        "append: {reps} sessions, avg {} records, {:.0} KB text each; p50 {:.0} ms, max {:.0} ms",
        docs / reps,
        bytes as f64 / reps as f64 / 1e3,
        pct(&mut times.clone(), 0.5),
        pct(&mut times, 1.0)
    );
    Ok(())
}

/// Small hand-made records, each query with the records it should find.
fn quality_cmd() -> Result<()> {
    let texts = [
        "Вчера была ошибка в сборке",
        "Исправил две ошибки в тесте",
        "Сборка упала с ошибкой компиляции",
        "Ошибок больше нет",
        "Error: permission denied while opening the file",
        "Файл не найден на диске",
        "Файл найден не там",
        "вызвать parse_transcript_line для каждой строки",
        "struct SessionManager { slots: Vec<Slot> }",
        "открыл crates/navak-store/src/lib.rs и поправил",
        "Конфигурация сервера поменялась",
        "Исходящие письма ждут подтверждения",
        "исходящий запрос отклонён",
        "Вопрос решён, закрываю",
        "Deserialization failed at line 3",
        "let mgr = SessionManager::new(config);",
        "Не работает поиск по истории",
        "поиск работает",
    ];
    let checks: Vec<(&str, Text, Vec<usize>)> = vec![
        ("ошибка", Text::Word("ошибка".into()), vec![0, 1, 2, 3]),
        ("ошибкой", Text::Word("ошибкой".into()), vec![0, 1, 2, 3]),
        ("сборка", Text::Word("сборка".into()), vec![0, 2]),
        ("исходящие", Text::Word("исходящие".into()), vec![11, 12]),
        ("конфигурации", Text::Word("конфигурации".into()), vec![10]),
        (
            "«файл не найден»",
            Text::Phrase("файл не найден".into()),
            vec![5],
        ),
        (
            "«не работает»",
            Text::Phrase("не работает".into()),
            vec![16],
        ),
        ("решен (без ё)", Text::Word("решен".into()), vec![13]),
        ("конфиг*", Text::Prefix("конфиг".into()), vec![10]),
        ("deserializ*", Text::Prefix("deserializ".into()), vec![14]),
        (
            "parse_transcript_line",
            Text::Ident("parse_transcript_line".into()),
            vec![7],
        ),
        (
            "transcript (часть snake_case)",
            Text::Word("transcript".into()),
            vec![7],
        ),
        (
            "SessionManager",
            Text::Ident("SessionManager".into()),
            vec![8, 15],
        ),
        (
            "Manager (часть CamelCase)",
            Text::Word("Manager".into()),
            vec![8, 15],
        ),
        (
            "crates/navak-store/src/lib.rs",
            Text::Ident("crates/navak-store/src/lib.rs".into()),
            vec![9],
        ),
        ("lib.rs", Text::Ident("lib.rs".into()), vec![9]),
        (
            "«permission denied»",
            Text::Phrase("permission denied".into()),
            vec![4],
        ),
    ];
    let docs: Vec<Doc> = texts
        .iter()
        .map(|t| Doc {
            project: "p".into(),
            session: "s".into(),
            ts: 0,
            role: "user".into(),
            tool: String::new(),
            text: (*t).into(),
        })
        .collect();
    let engines = ["tantivy", "tantivy-nostop", "fts", "fts-tri"];
    let mut results: Vec<Vec<String>> = vec![Vec::new(); checks.len()];
    for name in engines {
        let mut e: Box<dyn Engine> = match kind(name)? {
            Kind::Tantivy(an) => {
                let (mut b, index) = tan::Builder::in_ram(an)?;
                for d in &docs {
                    b.add(d)?;
                }
                b.finish()?;
                Box::new(tan::Reader::from_index(index, an)?)
            }
            Kind::Fts(tok) => {
                let mut b = fts::Builder::in_memory(tok)?;
                for d in &docs {
                    b.add(d)?;
                }
                Box::new(b.into_reader(tok)?)
            }
        };
        for (i, (_, t, want)) in checks.iter().enumerate() {
            let mut s = Search::new("q", t.clone());
            s.limit = 100;
            let cell = match e.search(&s) {
                Ok(h) => {
                    let got: std::collections::BTreeSet<usize> =
                        h.iter().map(|h| h.id as usize).collect();
                    let found = want.iter().filter(|w| got.contains(w)).count();
                    let extra = got.iter().filter(|g| !want.contains(g)).count();
                    if extra > 0 {
                        format!("{found}/{} (+{extra} лишн.)", want.len())
                    } else {
                        format!("{found}/{}", want.len())
                    }
                }
                Err(_) => "ошибка запроса".into(),
            };
            results[i].push(cell);
        }
    }
    println!("| запрос | {} |", engines.join(" | "));
    println!("|---|{}", "---|".repeat(engines.len()));
    for (i, (name, _, _)) in checks.iter().enumerate() {
        println!("| {} | {} |", name, results[i].join(" | "));
    }
    Ok(())
}

//! One searchable record and the two sources of records: the synthetic corpus
//! (JSON lines written by `gen`) and Claude Code transcripts (read only).

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One message, tool call or tool output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Doc {
    /// Project (working directory).
    pub project: String,
    /// Session id.
    pub session: String,
    /// Unix seconds.
    pub ts: i64,
    /// `user`, `assistant`, `tool_use` or `tool_result`.
    pub role: String,
    /// Tool name for tool calls and outputs, empty otherwise.
    pub tool: String,
    /// Searchable text.
    pub text: String,
}

/// Reads the synthetic corpus line by line.
pub fn read_corpus(path: &Path, mut f: impl FnMut(Doc)) -> std::io::Result<()> {
    let r = BufReader::with_capacity(1 << 20, File::open(path)?);
    for line in r.lines() {
        let line = line?;
        if let Ok(d) = serde_json::from_str::<Doc>(&line) {
            f(d);
        }
    }
    Ok(())
}

/// All `*.jsonl` files under `root`, recursively, sorted for a stable order.
pub fn transcript_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "jsonl") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Reads one Claude Code transcript and yields its messages, tool calls and
/// tool outputs. Lines that are not messages are skipped.
pub fn read_transcript(path: &Path, mut f: impl FnMut(Doc)) -> std::io::Result<()> {
    let r = BufReader::with_capacity(1 << 20, File::open(path)?);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut tool_names: std::collections::HashMap<String, String> = Default::default();
    for line in r.lines() {
        let Ok(line) = line else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if kind != "user" && kind != "assistant" {
            continue;
        }
        let project = v
            .get("cwd")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_owned();
        let session = v
            .get("sessionId")
            .and_then(|t| t.as_str())
            .map_or_else(|| stem.clone(), str::to_owned);
        let ts = v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .map_or(0, parse_rfc3339);
        let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
            continue;
        };
        let mut emit = |role: &str, tool: &str, text: String| {
            if !text.trim().is_empty() {
                f(Doc {
                    project: project.clone(),
                    session: session.clone(),
                    ts,
                    role: role.to_owned(),
                    tool: tool.to_owned(),
                    text,
                });
            }
        };
        match content {
            serde_json::Value::String(s) => emit(kind, "", s.clone()),
            serde_json::Value::Array(blocks) => {
                for b in blocks {
                    match b.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                        "text" => {
                            let t = b.get("text").and_then(|t| t.as_str()).unwrap_or("");
                            emit(kind, "", t.to_owned());
                        }
                        "tool_use" => {
                            let name = b
                                .get("name")
                                .and_then(|t| t.as_str())
                                .unwrap_or("")
                                .to_owned();
                            if let Some(id) = b.get("id").and_then(|t| t.as_str()) {
                                tool_names.insert(id.to_owned(), name.clone());
                            }
                            let input = b.get("input").map(|i| i.to_string()).unwrap_or_default();
                            emit("tool_use", &name, input);
                        }
                        "tool_result" => {
                            let name = b
                                .get("tool_use_id")
                                .and_then(|t| t.as_str())
                                .and_then(|id| tool_names.get(id))
                                .cloned()
                                .unwrap_or_default();
                            let text = match b.get("content") {
                                Some(serde_json::Value::String(s)) => s.clone(),
                                Some(serde_json::Value::Array(parts)) => parts
                                    .iter()
                                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                                _ => String::new(),
                            };
                            emit("tool_result", &name, text);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// `2026-12-05T10:11:12.345Z` to Unix seconds; 0 when it does not parse.
fn parse_rfc3339(s: &str) -> i64 {
    let b = s.as_bytes();
    if b.len() < 19 {
        return 0;
    }
    let num = |a: usize, z: usize| s.get(a..z).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(se)) = (
        num(0, 4),
        num(5, 7),
        num(8, 10),
        num(11, 13),
        num(14, 16),
        num(17, 19),
    ) else {
        return 0;
    };
    days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

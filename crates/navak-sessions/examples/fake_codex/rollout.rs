//! Passive on-disk history for the optional phone fixture. The copied fake's
//! local-responses marker names a UTC calendar date; an empty marker keeps
//! the ordinary relay fixture without a rollout.
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::PathBuf,
};

fn location(thread: &str) -> io::Result<Option<(String, PathBuf)>> {
    let marker = match fs::read_to_string(super::beside("local-responses")) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let day = marker.trim();
    if day.is_empty() {
        return Ok(None);
    }
    let valid_date = day.len() == 10
        && day.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    if !valid_date || !uuid::Uuid::parse_str(thread).is_ok_and(|id| id.to_string() == thread) {
        return Err(io::Error::other("invalid rollout fixture identity"));
    }
    let home = PathBuf::from(
        std::env::var_os("CODEX_HOME").ok_or_else(|| io::Error::other("missing fixture home"))?,
    )
    .canonicalize()?;
    let exe = super::exe().canonicalize()?;
    if !exe
        .parent()
        .is_some_and(|root| home != root && home.starts_with(root))
    {
        return Err(io::Error::other(
            "rollout must stay inside the copied fixture",
        ));
    }
    let dir = home.join("sessions").join(day.replace('-', "/"));
    let file = dir.join(format!("rollout-{day}T12-00-00-{thread}.jsonl"));
    Ok(Some((format!("{day}T12:00:00Z"), file)))
}

pub(super) fn start(thread: &str, params: &Value) -> io::Result<()> {
    let Some((timestamp, path)) = location(thread)? else {
        return Ok(());
    };
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| io::Error::other("missing rollout directory"))?,
    )?;
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    writeln!(
        file,
        "{}",
        json!({"timestamp":timestamp,"type":"session_meta","payload":{
            "id":thread,"cwd":params["cwd"],"source":"appServer","model_provider":params["modelProvider"]
        }})
    )
}

pub(super) fn message(thread: &str, item: &Value) -> io::Result<()> {
    let (role, kind, text) = match item.get("type").and_then(Value::as_str) {
        Some("userMessage") => ("user", "input_text", item.pointer("/content/0/text")),
        Some("agentMessage") => ("assistant", "output_text", item.get("text")),
        _ => return Ok(()),
    };
    let Some((timestamp, path)) = location(thread)? else {
        return Ok(());
    };
    let text = text
        .and_then(Value::as_str)
        .ok_or_else(|| io::Error::other("missing fixture message text"))?;
    let mut file = OpenOptions::new().append(true).open(path)?;
    writeln!(
        file,
        "{}",
        json!({"timestamp":timestamp,"type":"response_item","payload":{
            "type":"message","role":role,"content":[{"type":kind,"text":text}]
        }})
    )
}

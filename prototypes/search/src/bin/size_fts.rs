//! Executable-size probe: baseline plus bundled SQLite with an FTS5 table.

use std::io::BufRead;

fn main() -> rusqlite::Result<()> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE VIRTUAL TABLE fts USING fts5(text, tokenize='unicode61 remove_diacritics 2');",
    )?;
    let stdin = std::io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        db.execute("INSERT INTO fts(text) VALUES (?1)", [line])?;
    }
    let n: i64 = db.query_row(
        "SELECT count(*) FROM fts WHERE fts MATCH '\"ошибка\"'",
        [],
        |r| r.get(0),
    )?;
    println!("{n}");
    Ok(())
}

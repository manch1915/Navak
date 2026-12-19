//! Baseline for the executable-size comparison: reads JSON lines, no search engine.

use std::io::BufRead;

fn main() {
    let stdin = std::io::stdin();
    let mut n = 0usize;
    for line in stdin.lock().lines().map_while(Result::ok) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
            n += v.as_object().map_or(0, |o| o.len());
        }
    }
    println!("{n}");
}

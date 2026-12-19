//! Time on a megabyte of ordinary output with no secrets. Prints the time; no fixed
//! threshold, which would flicker between machines and build profiles.

mod common;

use std::time::Instant;

use common::*;
use navak_redact::{Rules, StreamRedactor};

/// About 1 MiB of code, logs, prose, hashes and paths without a single secret.
fn megabyte() -> String {
    let mut text = String::with_capacity(1 << 20);
    let mut seed = 1;
    while text.len() < 1 << 20 {
        seed += 1;
        text.push_str(&format!("commit {}\n", rnd(seed, 40, HEX)));
        text.push_str("    let key = self.cache_key(&request);\n");
        text.push_str("    if token.is_empty() { return Err(Error::NoToken); }\n");
        text.push_str(
            "2026-12-05T10:00:00Z INFO navak_engine: session started in C:\\Projects\\navak\n",
        );
        text.push_str("Пароль хранится в хранилище Windows, токен в журнал не пишется.\n");
        text.push_str(&format!("checksum = \"{}\"\n", rnd(seed + 7, 64, HEX)));
        text.push_str(&format!(
            "session 550e8400-e29b-41d4-a716-{}\n",
            rnd(seed + 9, 12, HEX)
        ));
        text.push_str(
            "The quick brown fox jumps over the lazy dog; see https://example.org/docs?page=2.\n",
        );
    }
    text
}

#[test]
fn one_megabyte_without_secrets_is_left_as_is() {
    let r = redactor();
    let text = megabyte();
    let started = Instant::now();
    let out = r.redact(&text);
    let took = started.elapsed();
    println!("redact {} bytes: {took:?}", text.len());
    assert!(
        out.is_clean(),
        "false positives: {:?}",
        out.spans.iter().take(3).collect::<Vec<_>>()
    );
    assert_eq!(out.text, text);
}

#[test]
fn one_megabyte_streamed_in_4_kib_chunks() {
    let r = redactor();
    let text = megabyte();
    let started = Instant::now();
    let mut stream = StreamRedactor::new(&r);
    let mut shown = String::with_capacity(text.len());
    for chunk in pieces(&text, 4096) {
        shown.push_str(&stream.push(chunk).text);
    }
    shown.push_str(&stream.finish().text);
    println!(
        "stream {} bytes in 4 KiB chunks: {:?}",
        text.len(),
        started.elapsed()
    );
    assert_eq!(shown, text);
}

#[test]
fn builtin_rules_load_and_cover_the_listed_providers() {
    let rules = Rules::builtin().unwrap();
    let ids: Vec<&str> = rules.ids().collect();
    for id in [
        "openai-api-key",
        "anthropic-api-key",
        "github-token",
        "gitlab-token",
        "aws-access-key-id",
        "google-api-key",
        "stripe-secret-key",
        "slack-token",
        "telegram-bot-token",
        "npm-token",
        "jwt",
        "private-key",
        "bearer-token",
        "url-password",
        "generic-secret",
    ] {
        assert!(ids.contains(&id), "{id} missing");
    }
    println!("{} built-in rules", rules.len());
}

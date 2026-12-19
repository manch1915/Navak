//! Known values in the forms they take inside other text, in streams, cut to size and
//! found by fingerprints. Every value here is made up and says so.

#![allow(clippy::unwrap_used, reason = "test helpers")]

use std::time::Instant;

use crate::common::*;
use navak_redact::{Fingerprints, KnownSecrets, KnownStream, Lang, Redacted};

/// A made-up value with characters that every encoding treats differently.
const ODD: &str = "made-up/test+value=\"q\"\\é~";

fn known(values: &[&str]) -> KnownSecrets {
    KnownSecrets::from_values(values.iter().copied())
}

/// Reference base64, written apart from the crate's own encoder.
fn b64(bytes: &[u8], url_safe: bool, pad: bool) -> String {
    // `URLSAFE` of the helpers is an alphabet for random strings, ordered `_-`; base64url
    // ends with `-_`.
    let url = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let alphabet: Vec<char> = if url_safe { url } else { BASE64 }.chars().collect();
    let mut bits = String::new();
    for b in bytes {
        bits.push_str(&format!("{b:08b}"));
    }
    while !bits.len().is_multiple_of(6) {
        bits.push('0');
    }
    let mut out: String = bits
        .as_bytes()
        .chunks(6)
        .map(|six| {
            let n = usize::from_str_radix(std::str::from_utf8(six).unwrap(), 2).unwrap();
            alphabet[n]
        })
        .collect();
    if pad {
        while !out.len().is_multiple_of(4) {
            out.push('=');
        }
    }
    out
}

fn assert_masked(k: &KnownSecrets, text: &str, secret_part: &str) {
    let out = k.redact(text, Lang::En);
    assert!(!out.is_clean(), "nothing masked in {text:?}");
    assert!(
        !out.text.contains(secret_part),
        "{secret_part:?} left in {:?}",
        out.text
    );
}

#[test]
fn value_is_masked_as_is_and_json_escaped() {
    let k = known(&[ODD]);
    assert_masked(&k, &format!("x {ODD} y"), ODD);
    let json = r#"made-up/test+value=\"q\"\\é~"#;
    assert_masked(&k, &format!(r#"{{"token":"{json}"}}"#), json);
    let slashed = r#"made-up\/test+value=\"q\"\\é~"#;
    assert_masked(&k, &format!(r#"{{"token":"{slashed}"}}"#), slashed);
    let ascii = r#"made-up/test+value=\"q\"\\é~"#;
    assert_masked(&k, &format!(r#"{{"token":"{ascii}"}}"#), ascii);
    let twice = r#"made-up/test+value=\\\"q\\\"\\\\é~"#;
    assert_masked(&k, &format!(r#"{{"args":"{{\"t\":\"{twice}\"}}"}}"#), twice);
}

#[test]
fn value_is_masked_url_encoded_in_both_cases_and_with_plus() {
    let v = "made-up test+value/1=2";
    let k = known(&[v]);
    for encoded in [
        "made-up%20test%2Bvalue%2F1%3D2",
        "made-up%20test%2bvalue%2f1%3d2",
        "made-up+test%2Bvalue%2F1%3D2",
    ] {
        assert_masked(
            &k,
            &format!("GET https://example.org/cb?code={encoded}&x=1"),
            encoded,
        );
    }
}

#[test]
fn value_is_masked_in_hex_of_both_cases() {
    let v = cat(&["made-up-", &rnd(5, 12, ALNUM)]);
    let k = known(&[&v]);
    let lower: String = v.bytes().map(|b| format!("{b:02x}")).collect();
    let upper = lower.to_uppercase();
    assert_masked(&k, &format!("dump: {lower}\n"), &lower);
    assert_masked(&k, &format!("DUMP={upper};"), &upper);
}

/// Base64 characters of `blob` that carry at least one bit of the bytes `from..to`.
fn carrying(from: usize, to: usize) -> std::ops::Range<usize> {
    (8 * from / 6)..(8 * to).div_ceil(6)
}

#[test]
fn value_is_masked_in_base64_at_every_offset_alphabet_and_padding() {
    let v = cat(&["made-up:", &rnd(6, 20, BASE64), "?>~"]);
    let k = known(&[&v]);
    for prefix in 0..6 {
        for suffix in 0..4 {
            for url_safe in [false, true] {
                for pad in [false, true] {
                    let mut data = "u".repeat(prefix).into_bytes();
                    data.extend_from_slice(v.as_bytes());
                    data.extend(std::iter::repeat_n(b'z', suffix));
                    let blob = b64(&data, url_safe, pad);
                    let text = format!("Authorization: Basic {blob}\r\n");
                    let at = "Authorization: Basic ".len();
                    let out = k.redact(&text, Lang::En);
                    let need = carrying(prefix, prefix + v.len());
                    let case = format!("prefix {prefix} suffix {suffix} url {url_safe} pad {pad}");
                    assert_eq!(out.spans.len(), 1, "{case}");
                    let got = &out.spans[0].range;
                    assert!(
                        got.start <= at + need.start && got.end >= at + need.end,
                        "{case}: masked {got:?}, value bits in {need:?} + {at}"
                    );
                    if prefix == 0 && suffix == 0 {
                        assert_eq!(*got, at..at + blob.len(), "{case}: whole blob");
                    }
                }
            }
        }
    }
}

#[test]
fn basic_auth_of_login_and_key_is_masked() {
    let key = cat(&["made-up-key-", &rnd(7, 24, ALNUM)]);
    let k = known(&[&key]);
    let header = format!(
        "Authorization: Basic {}",
        b64(format!("someone:{key}").as_bytes(), false, true)
    );
    let out = k.redact(&header, Lang::En);
    assert_eq!(out.spans.len(), 1);
    assert!(out.text.ends_with("‹secret: known-secret›"), "{}", out.text);
}

#[test]
fn a_plain_alphanumeric_value_has_few_patterns() {
    let k = known(&[&cat(&["madeup", &rnd(8, 30, ALNUM)])]);
    // As is, three offsets in two alphabets, hex in two cases.
    assert!(k.patterns() <= 9, "{}", k.patterns());
}

#[test]
fn values_never_show_in_debug_and_extended_adds_values() {
    let v = cat(&["made-up-", &rnd(9, 20, ALNUM)]);
    let w = cat(&["made-up-", &rnd(10, 20, ALNUM)]);
    let k = known(&[&v]);
    let more = k.extended([w.clone(), "short".to_owned()]);
    assert_eq!(more.len(), 2);
    assert_eq!(more.ignored(), 1);
    let debug = format!("{k:?} {more:?}");
    assert!(!debug.contains(&v) && !debug.contains(&w), "{debug}");
    assert!(
        !more
            .redact(&format!("{v} {w}"), Lang::En)
            .text
            .contains("made-up")
    );
}

/// Made-up values and a text holding each of them in several forms among filler.
fn corpus(seed: u64, values: usize, len: usize) -> (Vec<String>, String) {
    let vals: Vec<String> = (0..values)
        .map(|i| cat(&["made-up-", &rnd(seed + i as u64, 16 + i % 20, URLSAFE)]))
        .collect();
    let mut text = String::with_capacity(len + 4096);
    let mut n = seed;
    while text.len() < len {
        n += 1;
        let v = &vals[usize::try_from(n).unwrap() % vals.len()];
        let form = match n % 5 {
            0 => v.clone(),
            1 => b64(v.as_bytes(), false, true),
            2 => b64(format!("u:{v}").as_bytes(), true, false),
            3 => v.bytes().map(|b| format!("{b:02X}")).collect(),
            _ => v.bytes().map(|b| format!("{b:02x}")).collect(),
        };
        text.push_str(&format!("line {n} ünïcødé {} ", rnd(n, 30, ALNUM)));
        text.push_str(&form);
        text.push_str(&" filler text; ".repeat(usize::try_from(n % 9).unwrap()));
        text.push('\n');
    }
    (vals, text)
}

fn feed(k: &KnownSecrets, chunks: &[&str]) -> Redacted {
    let mut stream = KnownStream::new(k, Lang::En);
    let mut all = Redacted::default();
    for chunk in chunks {
        let part = stream.push(chunk);
        all.text.push_str(&part.text);
        all.spans.extend(part.spans);
        assert!(
            stream.held() <= 2 * k.hold() + chunk.len(),
            "held {}",
            stream.held()
        );
    }
    let rest = stream.finish();
    all.text.push_str(&rest.text);
    all.spans.extend(rest.spans);
    all
}

/// `text` cut at pseudo-random char boundaries into pieces of 1 to `max` bytes.
fn random_pieces(text: &str, seed: u64, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut state = seed | 1;
    while at < text.len() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let step = 1 + usize::try_from(state % max as u64).unwrap();
        let mut end = (at + step).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        out.push(&text[at..end]);
        at = end;
    }
    out
}

#[test]
fn stream_equals_whole_text_for_random_cuts() {
    for seed in 0..40u64 {
        let (vals, text) = corpus(seed * 100, 6, 6_000);
        let k = KnownSecrets::from_values(vals.iter().cloned());
        let whole = k.redact(&text, Lang::En);
        assert!(whole.spans.len() > 20, "seed {seed}");
        let max = [1, 3, 17, 64, 500][usize::try_from(seed).unwrap() % 5];
        let pieces = random_pieces(&text, seed + 1, max);
        let out = feed(&k, &pieces);
        assert_eq!(out, whole, "seed {seed}, pieces up to {max}");
        for v in &vals {
            assert!(!out.text.contains(v.as_str()), "seed {seed}");
        }
    }
}

#[test]
fn value_split_at_every_byte_is_masked() {
    let v = cat(&["made-up-", &rnd(11, 24, BASE64)]);
    let k = known(&[&v]);
    let text = format!(
        "before {v} middle {} after\n",
        b64(format!("x{v}").as_bytes(), false, true)
    );
    let whole = k.redact(&text, Lang::En);
    assert_eq!(whole.spans.len(), 2);
    for i in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
        let (a, b) = text.split_at(i);
        assert_eq!(feed(&k, &[a, b]), whole, "split at {i}");
    }
}

#[test]
fn long_stream_keeps_memory_bounded() {
    let (vals, text) = corpus(7_000, 10, 256 * 1024);
    let k = KnownSecrets::from_values(vals.iter().cloned());
    let mut stream = KnownStream::new(&k, Lang::En);
    let mut most = 0;
    let mut shown = 0;
    for _ in 0..16 {
        for chunk in pieces(&text, 4096) {
            shown += stream.push(chunk).text.len();
            most = most.max(stream.held());
        }
    }
    shown += stream.finish().text.len();
    assert!(most <= 2 * k.hold() + 4096, "held up to {most}");
    assert!(shown > 16 * 200 * 1024);
}

#[test]
fn stream_with_no_values_holds_nothing() {
    let k = KnownSecrets::new();
    let mut stream = KnownStream::new(&k, Lang::Ru);
    assert_eq!(stream.push("abc").text, "abc");
    assert_eq!(stream.held(), 0);
}

#[test]
fn truncation_masks_first_and_never_cuts_a_label_or_a_char() {
    let v = cat(&["made-up-", &rnd(12, 20, ALNUM)]);
    let k = known(&[&v]);
    let text = format!("ёж {v} ü {v}");
    let full = k.redact(&text, Lang::Ru);
    let label = Lang::Ru.label("known-secret");
    for max in 0..full.text.len() + 3 {
        let cut = k.redact_truncated(&text, Lang::Ru, max);
        assert!(cut.text.len() <= max, "max {max}");
        assert!(full.text.starts_with(&cut.text), "max {max}");
        assert_eq!(cut.cut, max < full.text.len(), "max {max}");
        assert!(!cut.text.contains(&v[..8]), "max {max}: {}", cut.text);
        // Never inside a label: what is left ends before a label or right after one.
        let labels = cut.text.matches(label.as_str()).count();
        assert_eq!(cut.spans.len(), labels, "max {max}");
        assert!(
            cut.text
                .rsplit_once('‹')
                .is_none_or(|(_, tail)| tail.contains('›')),
            "max {max}: {}",
            cut.text
        );
    }
}

#[test]
fn redactor_truncation_masks_a_value_the_cut_would_split() {
    let v = cat(&["made-up-", &rnd(13, 30, ALNUM)]);
    let r = redactor_with(&[&v]);
    let text = format!("value: {v}");
    let out = r.redact_truncated(&text, 20);
    assert!(out.cut);
    assert_eq!(
        out.text, "value: ",
        "label does not fit, the value is not shown"
    );
    let wide = r.redact_truncated(&text, 200);
    assert!(!wide.cut);
    assert_eq!(wide.text, "value: ‹secret: known-secret›");
}

#[test]
fn fingerprints_find_what_the_values_find() {
    let (vals, text) = corpus(300, 8, 20_000);
    let k = KnownSecrets::from_values(vals.iter().cloned());
    let salt = [7u8; 32];
    let prints = Fingerprints::build(&k, salt);
    assert_eq!(prints.len(), k.patterns());
    assert_eq!(prints.find_ranges(&text), k.find_ranges(&text));

    // Sent over the pipe and read back, it still finds them; it holds no value.
    let wire = toml::to_string(&prints).unwrap();
    for v in &vals {
        assert!(!wire.contains(v.as_str()));
    }
    let back: Fingerprints = toml::from_str(&wire).unwrap();
    assert_eq!(back.find_ranges(&text), k.find_ranges(&text));
    let debug = format!("{back:?}");
    assert!(!debug.contains("salt"), "{debug}");
}

#[test]
fn fingerprints_with_another_salt_do_not_match_old_ones() {
    let v = cat(&["made-up-", &rnd(14, 20, ALNUM)]);
    let k = known(&[&v]);
    let a = toml::to_string(&Fingerprints::build(&k, [1; 32])).unwrap();
    let b = toml::to_string(&Fingerprints::build(&k, [2; 32])).unwrap();
    assert_ne!(a, b);
    let empty = Fingerprints::build(&KnownSecrets::new(), [3; 32]);
    assert!(empty.is_empty());
    assert!(empty.find_ranges("anything at all").is_empty());
}

#[test]
fn one_mebibyte_with_50_known_values() {
    let (vals, text) = corpus(9_000, 50, 1 << 20);
    let k = KnownSecrets::from_values(vals.iter().cloned());
    assert_eq!(k.len(), 50);

    let started = Instant::now();
    let whole = k.redact(&text, Lang::En);
    let took_whole = started.elapsed();

    let started = Instant::now();
    let mut stream = KnownStream::new(&k, Lang::En);
    let mut streamed = String::with_capacity(text.len());
    for chunk in pieces(&text, 4096) {
        streamed.push_str(&stream.push(chunk).text);
    }
    streamed.push_str(&stream.finish().text);
    let took_stream = started.elapsed();

    let prints = Fingerprints::build(&k, [9; 32]);
    let started = Instant::now();
    let by_prints = prints.find_ranges(&text);
    let took_prints = started.elapsed();

    println!(
        "1 MiB, 50 values, {} patterns, {} hits: whole {took_whole:?}, stream {took_stream:?}, fingerprints {took_prints:?}",
        k.patterns(),
        whole.spans.len()
    );
    assert_eq!(streamed, whole.text);
    assert_eq!(by_prints, k.find_ranges(&text));
    for v in &vals {
        assert!(!whole.text.contains(v.as_str()));
    }
    // Generous: debug builds on a busy machine. Release is in milliseconds.
    assert!(took_whole.as_secs() < 5, "{took_whole:?}");
    assert!(took_stream.as_secs() < 10, "{took_stream:?}");
    assert!(took_prints.as_secs() < 60, "{took_prints:?}");
}

#[test]
fn known_stream_debug_does_not_show_the_held_back_start_of_a_value() {
    let value = cat(&["made-up-known-", &rnd(72, 24, ALNUM)]);
    let k = known(&[&value]);
    let mut stream = KnownStream::new(&k, Lang::En);
    let head = &value[..value.len() - 4];
    let shown = stream.push(&cat(&["first line\n", head]));
    assert!(!shown.text.contains(head));
    let debug = format!("{stream:?}");
    assert!(
        !debug.contains(head) && !debug.contains(&value) && !debug.contains("made-up-known-"),
        "KnownStream Debug output shows held-back text: {debug}"
    );
}

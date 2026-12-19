//! Masking output that comes in chunks.

use crate::common;

use common::*;
use navak_redact::{MAX_HOLD, Redacted, Redactor, StreamRedactor};

/// Feeds `chunks` and returns the whole output.
fn feed<'a>(r: &Redactor, chunks: impl IntoIterator<Item = &'a str>) -> Redacted {
    let mut stream = StreamRedactor::new(r);
    let mut all = Redacted::default();
    for chunk in chunks {
        let part = stream.push(chunk);
        all.text.push_str(&part.text);
        all.spans.extend(part.spans);
    }
    let rest = stream.finish();
    all.text.push_str(&rest.text);
    all.spans.extend(rest.spans);
    all
}

fn split_at_every_byte(text: &str) -> impl Iterator<Item = (&str, &str)> {
    (0..=text.len())
        .filter(|&i| text.is_char_boundary(i))
        .map(|i| text.split_at(i))
}

#[test]
fn a_buffer_cut_keeps_a_confirmed_owner_capture_and_its_growing_tail() {
    use navak_redact::{HOLD, KnownSecrets, Lang, Rules};
    let rules = Rules::from_toml("[[rule]]\nid='fixture'\nregex='mark:([λβ🧪]+)'\n").unwrap();
    let redactor = Redactor::new(rules, KnownSecrets::new(), Lang::En);
    let prefix = format!("{}mark:", ".".repeat(MAX_HOLD - HOLD));
    let short = "λβ🧪β";
    let padding = ".".repeat(HOLD + 2 - short.len());
    let complete = format!("{prefix}{short}{padding}");
    let growing = format!("{prefix}{}", "λ".repeat(HOLD / 2 + 4));
    for (first, next, end) in [
        (&complete, ";right", prefix.len() + short.len()),
        (&growing, "🧪β;right", growing.len() + "🧪β".len()),
    ] {
        let mut stream = StreamRedactor::new(&redactor);
        let head = stream.push(first);
        assert!(
            !head.text.is_empty(),
            "the safe prefix should make progress"
        );
        if first == &growing {
            assert!(
                head.spans.is_empty(),
                "the growing capture still fits in the buffer"
            );
        }
        let next = stream.push(next);
        let last = stream.finish();
        let shown = [head.text, next.text, last.text].concat();
        let spans: Vec<_> = head
            .spans
            .into_iter()
            .chain(next.spans)
            .chain(last.spans)
            .collect();
        let suffix = if first == &complete {
            padding.as_str()
        } else {
            ""
        };
        let expected = format!("{prefix}{}{suffix};right", Lang::En.label("fixture"));
        assert!(shown == expected, "safe neighbours or the capture changed");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, prefix.len()..end);
        assert_eq!(&*spans[0].rule, "fixture");
    }
}

#[test]
fn a_capture_after_a_line_break_keeps_its_owner_rule_context() {
    use navak_redact::{HOLD, KnownSecrets, Lang, Rules};
    let rules = Rules::from_toml("[[rule]]\nid='fixture'\nregex='marker:\\n(λ+)'\n").unwrap();
    let redactor = Redactor::new(rules, KnownSecrets::new(), Lang::En);
    let prefix = "left marker:\n";
    let value = "λλ";
    let suffix = format!(";{} right", ".".repeat(HOLD));
    let text = format!("{prefix}{value}{suffix}");
    let result = feed(&redactor, [text.as_str(), ""]);
    assert!(result.text == format!("{prefix}{}{suffix}", Lang::En.label("fixture")));
    assert_eq!(result.spans.len(), 1);
    assert_eq!(
        result.spans[0].range,
        prefix.len()..prefix.len() + value.len()
    );
}

#[test]
fn a_confirmed_capture_larger_than_the_buffer_keeps_its_exact_coverage() {
    use navak_redact::{KnownSecrets, Lang, Rules};
    let rules = Rules::from_toml("[[rule]]\nid='fixture'\nregex='mark:(λ+);'\n").unwrap();
    let redactor = Redactor::new(rules, KnownSecrets::new(), Lang::En);
    let prefix = "safe mark:";
    let value = "λ".repeat(MAX_HOLD / 2 + 24);
    let first = format!("{prefix}{value};left");
    let mut stream = StreamRedactor::new(&redactor);
    let head = stream.push(&first);
    assert!(!head.text.is_empty());
    assert!(head.spans.iter().all(|s| s.range.end <= first.len()));
    let next = stream.push(" right");
    let last = stream.finish();
    let shown = [head.text, next.text, last.text].concat();
    assert!(shown == format!("{prefix}{};left right", Lang::En.label("fixture")));
    let mut covered = prefix.len();
    for span in head.spans.into_iter().chain(next.spans).chain(last.spans) {
        assert_eq!(span.range.start, covered);
        assert!(first.is_char_boundary(span.range.end));
        assert_eq!(&*span.rule, "fixture");
        covered = span.range.end;
    }
    assert_eq!(covered, prefix.len() + value.len());
}

#[test]
fn a_secret_split_between_two_chunks_is_masked_at_every_split_point() {
    let r = redactor();
    let token = cat(&["gh", "p_", &rnd(1, 36, ALNUM)]);
    let text = format!(
        "строка один\nмой токен {token} тут\n{}\n",
        "filler ".repeat(200)
    );
    let whole = r.redact(&text);
    for (a, b) in split_at_every_byte(&text) {
        let out = feed(&r, [a, b]);
        assert_eq!(out, whole, "split at {}", a.len());
    }
}

#[test]
fn byte_by_byte_output_equals_the_whole_text_redacted() {
    let r = redactor();
    let (block, body) = pem("RSA ", 5, 30, "\n");
    let jwt = cat(&[
        "ey",
        "J",
        &rnd(6, 30, URLSAFE),
        ".ey",
        "J",
        &rnd(7, 50, URLSAFE),
        ".",
        &rnd(8, 43, URLSAFE),
    ]);
    let text = format!(
        "{}\nkey file:\n{block}\nsession={jwt}\nPASSWORD={}\n{}",
        "log line\n".repeat(300),
        rnd(9, 16, ALNUM),
        "tail line\n".repeat(300)
    );
    let chars: Vec<String> = text.chars().map(String::from).collect();
    let out = feed(&r, chars.iter().map(String::as_str));
    assert_eq!(out, r.redact(&text));
    assert!(!out.text.contains(&body));
}

#[test]
fn a_known_value_split_between_chunks_is_masked() {
    let value = rnd(10, 40, ALNUM);
    let r = redactor_with(&[&value]);
    let text = format!("start {value} end");
    for (a, b) in split_at_every_byte(&text) {
        let out = feed(&r, [a, b]);
        assert!(!out.text.contains(&value), "split at {}", a.len());
    }
}

#[test]
fn a_line_longer_than_the_hold_limit_is_let_out_and_still_masked() {
    let r = redactor();
    let token = cat(&["np", "m_", &rnd(11, 36, ALNUM)]);
    let line = format!(
        "{} {token} {}",
        "word ".repeat(MAX_HOLD / 5),
        "word ".repeat(MAX_HOLD / 5)
    );
    let mut stream = StreamRedactor::new(&r);
    let mut shown = String::new();
    for chunk in line.as_bytes().chunks(4096) {
        let part = stream.push(std::str::from_utf8(chunk).unwrap());
        shown.push_str(&part.text);
    }
    assert!(!shown.is_empty(), "nothing let out before the line ended");
    shown.push_str(&stream.finish().text);
    assert!(!shown.contains(&token));
    assert!(shown.contains("‹secret: npm-token›"));
}

#[test]
fn a_private_key_longer_than_the_hold_limit_is_masked_to_its_end() {
    let r = redactor();
    let (block, body) = pem("", 12, MAX_HOLD / 40, "\n");
    let text = format!("before\n{block}\nafter\n");
    let out = feed(
        &r,
        text.as_bytes()
            .chunks(1000)
            .map(|c| std::str::from_utf8(c).unwrap()),
    );
    assert!(!out.text.contains(&body[..64]));
    assert!(!out.text.contains(&body[body.len() - 64..]));
    assert_eq!(out.text, "before\n‹secret: private-key›\nafter\n");
}

#[test]
fn spans_count_from_the_start_of_the_stream() {
    let r = redactor();
    let token = cat(&["gh", "p_", &rnd(13, 36, ALNUM)]);
    let text = format!("{}{token}\n", "x\n".repeat(2000));
    let out = feed(
        &r,
        text.as_bytes()
            .chunks(333)
            .map(|c| std::str::from_utf8(c).unwrap()),
    );
    assert_eq!(out.spans.len(), 1);
    assert_eq!(&text[out.spans[0].range.clone()], token);
}

#[test]
fn debug_output_does_not_show_the_held_back_start_of_a_known_value() {
    let value = cat(&["made-up-known-", &rnd(71, 24, ALNUM)]);
    let r = redactor_with(&[&value]);
    let mut stream = StreamRedactor::new(&r);
    let head = &value[..value.len() - 4];
    let shown = stream.push(&cat(&["first line\n", head]));
    assert!(!shown.text.contains(head));
    let debug = format!("{stream:?}");
    assert!(
        !debug.contains(head) && !debug.contains(&value) && !debug.contains("made-up-known-"),
        "StreamRedactor Debug output shows held-back text: {debug}"
    );
}

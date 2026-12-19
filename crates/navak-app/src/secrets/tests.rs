use std::time::{Duration, Instant};

use navak_redact::Lang;
use serde_json::json;

use super::cache::MaskCache;
use super::reveal::{Reveals, SHOW_FOR};
use super::*;
use crate::feed::tests::{answer, call, live, opened, result, text_delta, user};
use crate::feed::{EntryId, EntryView};

/// A GitHub token, put together here so no whole one sits in the source.
fn token() -> String {
    format!("{}_{}{}", "ghp", "aB3dE5fG7hJ9kL1mN3", "pQ5rS7tU9vW1xY3zA5")
}

const LABEL: &str = "‹secret: github-token›";

fn on() -> Masker {
    Masker::on(Lang::En)
}

#[test]
fn a_token_becomes_its_label_and_its_value_is_kept_for_showing() {
    let text = format!("use {} here", token());
    let Some(masked) = on().mask(&text) else {
        panic!("not masked");
    };
    assert_eq!(masked.text, format!("use {LABEL} here"));
    assert_eq!(masked.secrets.len(), 1);
    assert_eq!(masked.secrets[0].value, token());
    assert!(!format!("{masked:?}").contains(&token()), "Debug hides it");
    assert_eq!(on().mask("nothing to see"), None);
    assert_eq!(Masker::off().mask(&text), None, "off: as before");
}

#[test]
fn a_growing_text_never_shows_the_start_of_a_token() {
    let whole = format!("key: {} ok", token());
    // Every point the stream may stop at.
    for end in 0..=whole.len() {
        let Some(part) = whole.get(..end) else {
            continue;
        };
        let shown = match on().shown(part, true) {
            Shown::Same => part.to_owned(),
            Shown::Prefix(cut) => part[..cut].to_owned(),
            Shown::Masked(masked) => masked.text,
        };
        assert!(!shown.contains("ghp_"), "at {end}: {shown:?}");
    }
    // Finished, all of it shows, masked.
    assert_eq!(
        on().shown(&whole, false),
        Shown::Masked(Masked {
            text: format!("key: {LABEL} ok"),
            secrets: vec![Secret {
                label: LABEL.to_owned(),
                value: token(),
            }],
        })
    );
}

#[test]
fn the_cut_waits_for_the_word_and_for_the_end_of_a_key_block() {
    assert_eq!(live_cut(""), 0);
    assert_eq!(live_cut("one two"), 4);
    assert_eq!(live_cut("one two "), 8);
    assert_eq!(live_cut("слово ещё"), "слово ".len());
    let open = "see\n-----BEGIN RSA PRIVATE KEY-----\nMIIE\n";
    assert_eq!(live_cut(open), 4);
    let closed = format!("{open}-----END RSA PRIVATE KEY-----\n");
    assert_eq!(live_cut(&closed), closed.len());
    // Off, a stream shows as it comes.
    assert_eq!(Masker::off().shown("one tw", true), Shown::Same);
}

#[test]
fn arguments_and_their_shared_form_are_masked_field_by_field() {
    let mut found = Vec::new();
    let input = json!({ "command": format!("curl -H 'x: {}'", token()), "n": 3, "list": ["a"] });
    let Some(masked) = on().mask_value(&input, &mut found) else {
        panic!("not masked");
    };
    assert_eq!(masked["command"], json!(format!("curl -H 'x: {LABEL}'")));
    assert_eq!(masked["n"], json!(3));
    assert_eq!(found.len(), 1);
    assert_eq!(on().mask_value(&json!({ "a": "b" }), &mut found), None);
    let canonical = ToolInput {
        command: Some(format!("echo {}", token())),
        file_path: Some("/a.rs".to_owned()),
        ..ToolInput::default()
    };
    let Some(shown) = on().mask_tool_input(&canonical, &mut found) else {
        panic!("not masked");
    };
    assert_eq!(shown.command.as_deref(), Some(&*format!("echo {LABEL}")));
    assert_eq!(shown.file_path.as_deref(), Some("/a.rs"));
}

#[test]
fn rows_show_masked_but_the_owners_own_message_as_written() {
    let secret = token();
    let feed = opened(vec![
        user("u1", &format!("my {secret}")),
        answer("a1", &format!("got {secret}")),
        call(
            "a2",
            "t1",
            "Bash",
            json!({ "command": format!("echo {secret}") }),
        ),
        result("t1", &format!("{secret}\n"), false),
    ]);
    let mut cache = MaskCache::new(true);
    for index in 0..feed.len() {
        cache.prepare(&feed, index, &on());
    }
    let mut seen = String::new();
    for index in 0..feed.len() {
        match cache.view(&feed, index) {
            Some(EntryView::User { text, .. }) => assert!(text.contains(&secret)),
            Some(EntryView::AgentText { text, .. }) => seen.push_str(text),
            Some(EntryView::Tool(card)) => {
                seen.push_str(&card.input.map(|v| v.to_string()).unwrap_or_default());
                seen.push_str(card.result.map(|r| r.content).unwrap_or_default());
            }
            _ => {}
        }
    }
    assert!(!seen.contains(&secret), "{seen}");
    assert_eq!(seen.matches(LABEL).count(), 3, "{seen}");
}

#[test]
fn drawing_a_row_again_masks_nothing_until_it_changes() {
    let mut feed = opened(vec![
        user("u1", "go"),
        answer("a1", &format!("k {}", token())),
    ]);
    let mut cache = MaskCache::new(true);
    assert!(cache.prepare(&feed, 1, &on()));
    // A hundred frames of scrolling past it.
    for _ in 0..100 {
        assert!(!cache.prepare(&feed, 1, &on()));
        assert!(cache.view(&feed, 1).is_some());
    }
    assert_eq!(cache.computed(), 1);
    let id = feed.id_at(1).unwrap_or(EntryId(0));
    assert_eq!(cache.secrets(id).len(), 1);
    // The row changes: masked once more.
    live(&mut feed, [text_delta("more ")]);
    let last = feed.len() - 1;
    cache.prepare(&feed, last, &on());
    cache.prepare(&feed, last, &on());
    assert_eq!(cache.computed(), 2);
}

#[test]
fn a_row_not_masked_for_its_revision_shows_nothing_rather_than_its_secret() {
    let mut feed = opened(vec![user("u1", "go")]);
    live(&mut feed, [text_delta("a ")]);
    let row = feed.len() - 1;
    let mut cache = MaskCache::new(true);
    cache.prepare(&feed, row, &on());
    live(&mut feed, [text_delta(&format!("{} ", token()))]);
    assert_eq!(cache.view(&feed, row), None, "stale");
    cache.prepare(&feed, row, &on());
    let Some(EntryView::AgentText { text, .. }) = cache.view(&feed, row) else {
        panic!("no text");
    };
    assert_eq!(text, format!("a {LABEL} "));
}

#[test]
fn switched_off_the_rows_are_as_before() {
    let feed = opened(vec![answer("a1", &format!("k {}", token()))]);
    let mut cache = MaskCache::new(true);
    cache.set_on(false);
    assert!(!cache.prepare(&feed, 0, &Masker::off()));
    assert_eq!(cache.view(&feed, 0), feed.entry(0));
    assert_eq!(cache.computed(), 0);
}

#[test]
fn a_shown_secret_hides_by_itself_and_all_hide_at_once() {
    let start = Instant::now();
    let (a, b) = (EntryId(1), EntryId(2));
    let mut reveals = Reveals::default();
    assert!(reveals.toggle(a, 0, start));
    reveals.show(b, 1, start + Duration::from_secs(5));
    assert!(reveals.is_shown(a, 0) && reveals.is_shown(b, 1));
    assert_eq!(reveals.next_hidden(a, 2), Some(1));
    assert_eq!(reveals.latest(b), Some(1));
    assert_eq!(reveals.next_expiry(), Some(start + SHOW_FOR));
    assert!(!reveals.expire(start + SHOW_FOR - Duration::from_millis(1)));
    assert!(reveals.expire(start + SHOW_FOR));
    assert!(!reveals.is_shown(a, 0) && reveals.is_shown(b, 1));
    assert!(!reveals.toggle(b, 1, start), "a second press hides");
    reveals.show(a, 0, start);
    reveals.show(b, 0, start);
    assert!(reveals.forget_row(a));
    assert!(reveals.hide_all());
    assert!(reveals.is_empty());
    assert!(!reveals.hide_all());
}

#[test]
fn a_request_cards_lines_are_masked_and_off_left_as_they_are() {
    use crate::requests::shown::{InputLines, ShownLine, mask_lines};
    let lines = || InputLines {
        lines: vec![
            ShownLine::Text(format!("export T={}", token())),
            ShownLine::Gap,
        ],
        text_lines: 1,
        widest: 0,
    };
    let masked = mask_lines(lines(), &on());
    assert_eq!(
        masked.lines[0],
        ShownLine::Text(format!("export T={LABEL}"))
    );
    assert_eq!(masked.lines[1], ShownLine::Gap);
    assert_eq!(masked.text_lines, 1);
    let off = mask_lines(lines(), &Masker::off());
    assert_eq!(
        off.lines[0],
        ShownLine::Text(format!("export T={}", token()))
    );
}

// ----- known values, by the engine's fingerprints -----

/// Made up and plain: no rule takes it for a key.
const KNOWN: &str = "plain-owner-value-for-tests";
/// `KNOWN` in base64.
const KNOWN_BASE64: &str = "cGxhaW4tb3duZXItdmFsdWUtZm9yLXRlc3Rz";
const KNOWN_LABEL: &str = "‹secret: known-secret›";

/// What the window gets from the engine for `values`: the event as it
/// travels, read back the way the window reads it. No value is in it.
fn known(values: &[&str], feed_rules: bool) -> Arc<Known> {
    let set = navak_redact::KnownSecrets::from_values(values.iter().copied());
    let prints = navak_redact::Fingerprints::build(&set, [42; 32]);
    let event = navak_ipc::KnownFingerprints {
        feed_rules,
        fingerprints: navak_ipc::FingerprintData(serde_json::to_value(&prints).unwrap()),
    };
    drop(set);
    let wire = serde_json::to_string(&event).unwrap();
    assert!(!wire.contains(KNOWN) && !wire.contains(KNOWN_BASE64));
    let back: navak_ipc::KnownFingerprints = serde_json::from_str(&wire).unwrap();
    Arc::new(Known::from_event(&back).unwrap())
}

/// The feed's masker given the engine's fingerprints.
fn with_known(values: &[&str], feed_rules: bool) -> Masker {
    on().with_known(Some(known(values, feed_rules))).for_feed()
}

#[test]
fn a_known_value_plain_and_in_base64_is_masked_from_fingerprints_alone() {
    let masker = with_known(&[KNOWN], true);
    let text = format!("value {KNOWN}, encoded {KNOWN_BASE64} end");

    let Some(masked) = masker.mask(&text) else {
        panic!("not masked");
    };

    assert_eq!(
        masked.text,
        format!("value {KNOWN_LABEL}, encoded {KNOWN_LABEL} end")
    );
    // Kept for showing on request, like a rule's find.
    let values: Vec<&str> = masked.secrets.iter().map(|s| s.value.as_str()).collect();
    assert_eq!(values, [KNOWN, KNOWN_BASE64]);
    assert!(!format!("{masker:?}").contains(KNOWN));
    // Without the fingerprints the same text passes: nothing else found it.
    assert_eq!(on().mask(&text), None);
    // Off stays off, known values or not.
    assert_eq!(
        Masker::off()
            .with_known(Some(known(&[KNOWN], true)))
            .mask(&text),
        None
    );
}

#[test]
fn feed_rules_off_shows_a_rule_find_and_still_masks_a_known_value() {
    let text = format!("t {} k {KNOWN} ", token());

    let rules_off = with_known(&[KNOWN], false).mask(&text);
    let rules_on = with_known(&[KNOWN], true).mask(&text);

    let Some(rules_off) = rules_off else {
        panic!("not masked");
    };
    assert_eq!(rules_off.text, format!("t {} k {KNOWN_LABEL} ", token()));
    let Some(rules_on) = rules_on else {
        panic!("not masked");
    };
    assert_eq!(rules_on.text, format!("t {LABEL} k {KNOWN_LABEL} "));
}

#[test]
fn ordinary_code_is_left_as_it_is() {
    let masker = with_known(&[KNOWN], true);
    let code = "fn main() {\n    let total = items.iter().map(|item| item.price).sum::<u64>();\n    println!(\"{total}\");\n}\n";

    assert_eq!(masker.mask(code), None);
    assert_eq!(masker.shown(code, false), Shown::Same);
}

#[test]
fn new_fingerprints_mask_a_newly_known_value_in_rows_already_masked() {
    let feed = opened(vec![
        user("u1", "go"),
        answer("a1", &format!("first {KNOWN} then")),
        call(
            "a2",
            "t1",
            "Bash",
            json!({ "command": format!("echo {KNOWN}") }),
        ),
        result("t1", &format!("{KNOWN_BASE64}\n"), false),
    ]);
    let mut cache = MaskCache::new(true);
    let before = with_known(&["another-made-up-value-0001"], true);
    for index in 0..feed.len() {
        cache.prepare(&feed, index, &before);
    }
    let shown = |cache: &MaskCache| {
        let mut seen = String::new();
        for index in 1..feed.len() {
            match cache.view(&feed, index) {
                Some(EntryView::AgentText { text, .. }) => seen.push_str(text),
                Some(EntryView::Tool(card)) => {
                    seen.push_str(&card.input.map(|v| v.to_string()).unwrap_or_default());
                    seen.push_str(card.result.map(|r| r.content).unwrap_or_default());
                }
                other => panic!("row {index}: {other:?}"),
            }
        }
        seen
    };
    assert!(shown(&cache).contains(KNOWN), "not known yet");

    // The engine learned the value: the same rows, the new fingerprints.
    let after = with_known(&["another-made-up-value-0001", KNOWN], true);
    for index in 0..feed.len() {
        cache.prepare(&feed, index, &after);
    }

    let seen = shown(&cache);
    assert!(
        !seen.contains(KNOWN) && !seen.contains(KNOWN_BASE64),
        "{seen}"
    );
    assert_eq!(seen.matches(KNOWN_LABEL).count(), 3, "{seen}");
    // Drawing again with the same set masks nothing more.
    let computed = cache.computed();
    for index in 0..feed.len() {
        cache.prepare(&feed, index, &after);
    }
    assert_eq!(cache.computed(), computed);
}

#[test]
fn a_request_cards_lines_mask_a_known_value() {
    use crate::requests::shown::{InputLines, ShownLine, mask_lines};
    let lines = InputLines {
        lines: vec![ShownLine::Text(format!("export T={KNOWN} G={}", token()))],
        text_lines: 1,
        widest: 0,
    };
    // A card's masker, as the requests view makes it: `feed_rules = false`
    // concerns the feed alone, so the card still masks the rule's find.
    let card = on().with_known(Some(known(&[KNOWN], false)));
    let masked = mask_lines(lines, &card);
    assert_eq!(
        masked.lines[0],
        ShownLine::Text(format!("export T={KNOWN_LABEL} G={LABEL}"))
    );
}

#[test]
fn the_sidebars_preview_line_masks_a_known_value_and_a_rule_find() {
    use navak_core::model::{AgentKind, ProjectId, SessionId, SessionState, SessionSummary};
    let summary = SessionSummary {
        provider: None,
        id: SessionId("s1".to_owned()),
        agent: AgentKind::Claude,
        project_id: ProjectId(1),
        title: "t".to_owned(),
        state: SessionState::Active,
        attention: None,
        pinned: false,
        archived: false,
        created_at: 1,
        last_activity_at: 1,
        preview: Some(format!("Using {KNOWN} and {}", token())),
    };
    let strings = crate::i18n::Language::English.strings();

    let shown = crate::sidebar::row_line(strings, &summary, &with_known(&[KNOWN], true))
        .map(|line| line.to_string());

    assert_eq!(
        shown.as_deref(),
        Some(&*format!("Using {KNOWN_LABEL} and {LABEL}"))
    );
}

#[test]
fn a_rule_find_partly_over_a_known_find_is_masked_once_from_the_first_start_to_the_last_end() {
    let rule: Arc<str> = Arc::from("github-token");
    let known: Arc<str> = Arc::from(navak_redact::KNOWN_SECRET);
    let merged = merge_finds(vec![
        (20..40, Arc::clone(&known)),
        (10..25, Arc::clone(&rule)),
        (50..55, Arc::clone(&rule)),
        (40..45, Arc::clone(&known)),
    ]);
    let shape: Vec<(std::ops::Range<usize>, &str)> = merged
        .iter()
        .map(|(range, label)| (range.clone(), &**label))
        .collect();
    // 10..25 and 20..40 overlap: one find under the first one's label; 40..45 only
    // touches it and stays apart.
    assert_eq!(
        shape,
        [
            (10..40, "github-token"),
            (40..45, navak_redact::KNOWN_SECRET),
            (50..55, "github-token"),
        ]
    );
}

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use serde_json::json;

use super::*;

fn one(old: &str, new: &str) -> DiffDoc {
    let input = DiffInput {
        hunks: vec![HunkInput {
            old: old.to_owned(),
            new: new.to_owned(),
            new_start: None,
        }],
    };
    match compute(&input, &AtomicBool::new(false)) {
        Ok(doc) => doc,
        Err(error) => panic!("no diff: {error:?}"),
    }
}

/// The diff as `±text` lines, a marker for a missing line ending.
fn render(doc: &DiffDoc) -> Vec<String> {
    doc.lines
        .iter()
        .map(|line| {
            let sign = match line.kind {
                LineKind::Context => ' ',
                LineKind::Removed => '-',
                LineKind::Added => '+',
            };
            let eol = if line.no_newline { " ∅" } else { "" };
            format!("{sign}{}{eol}", doc.text(line))
        })
        .collect()
}

#[test]
fn an_insertion_adds_lines_between_unchanged_ones() {
    let doc = one("a\nb\n", "a\nx\ny\nb\n");
    assert_eq!(render(&doc), [" a", "+x", "+y", " b"]);
    assert_eq!((doc.added, doc.removed), (2, 0));
}

#[test]
fn a_deletion_removes_lines() {
    let doc = one("a\nb\nc\n", "a\nc\n");
    assert_eq!(render(&doc), [" a", "-b", " c"]);
    assert_eq!((doc.added, doc.removed), (0, 1));
}

#[test]
fn a_replacement_marks_the_changed_words_inside_the_lines() {
    let doc = one("let x = compute(a, b);\n", "let x = compute(a, c);\n");
    assert_eq!(
        render(&doc),
        ["-let x = compute(a, b);", "+let x = compute(a, c);"]
    );
    let removed = &doc.lines[0];
    let added = &doc.lines[1];
    let part = |line: &DiffLine| -> Vec<String> {
        line.inline
            .iter()
            .map(|r| doc.text(line)[r.start as usize..r.end as usize].to_owned())
            .collect()
    };
    assert_eq!(part(removed), ["b"]);
    assert_eq!(part(added), ["c"]);
}

#[test]
fn lines_with_little_in_common_are_marked_whole() {
    let doc = one("alpha beta gamma\n", "одна совсем другая строка\n");
    assert!(doc.lines.iter().all(|line| line.inline.is_empty()));
}

#[test]
fn a_missing_final_newline_is_marked_on_its_side() {
    let doc = one("a\nb", "a\nb\n");
    assert_eq!(render(&doc), [" a", "-b ∅", "+b"]);
    // Both without a line ending: nothing to say.
    let doc = one("x", "y");
    assert_eq!(render(&doc), ["-x", "+y"]);
}

#[test]
fn crlf_lines_compare_and_show_without_their_ending() {
    let doc = one("a\r\nb\r\nc\r\n", "a\r\nB\r\nc\r\n");
    assert_eq!(render(&doc), [" a", "-b", "+B", " c"]);
    assert_eq!((doc.added, doc.removed), (1, 1));
    // A changed line ending alone is a change.
    let doc = one("a\r\n", "a\n");
    assert_eq!((doc.added, doc.removed), (1, 1));
}

#[test]
fn an_empty_side_is_all_added_or_all_removed() {
    let doc = one("", "fn a() {}\nfn b() {}\n");
    assert_eq!(render(&doc), ["+fn a() {}", "+fn b() {}"]);
    let doc = one("x\n", "");
    assert_eq!(render(&doc), ["-x"]);
    let doc = one("", "");
    assert!(doc.lines.is_empty());
    assert_eq!(doc.shown(&HashSet::new()), []);
}

#[test]
fn cyrillic_lines_mark_whole_characters() {
    let doc = one("ёлка зелёная\n", "ёлка красная\n");
    for line in &doc.lines {
        let text = doc.text(line);
        for range in &line.inline {
            assert!(text.is_char_boundary(range.start as usize));
            assert!(text.is_char_boundary(range.end as usize));
        }
    }
    let added = &doc.lines[1];
    let r = &added.inline[0];
    assert_eq!(
        &doc.text(added)[r.start as usize..r.end as usize],
        "красная"
    );
}

#[test]
fn the_count_is_of_lines_that_differ_across_hunks() {
    let input = DiffInput::from_edit(
        &json!({
            "file_path": "a.rs",
            "edits": [
                { "old_string": "a\nb\nc\n", "new_string": "a\nB\nc\nd\n" },
                { "old_string": "x\ny\n", "new_string": "" },
            ],
        }),
        None,
    );
    let Some(input) = input else {
        panic!("a multi-edit has hunks");
    };
    let doc = compute(&input, &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((doc.added, doc.removed), (2, 3));
    assert_eq!(doc.hunks.len(), 2);
    let shown = doc.shown(&HashSet::new());
    assert!(shown.contains(&Shown::Hunk(1)), "{shown:?}");
}

#[test]
fn long_unchanged_runs_fold_and_open() {
    let old: String = (0..200).map(|n| format!("line {n}\n")).collect();
    let new = old.replace("line 100\n", "line hundred\n");
    let doc = one(&old, &new);
    assert_eq!((doc.added, doc.removed), (1, 1));
    // Two folds: before and after the change, three lines kept around it.
    assert_eq!(
        doc.folds,
        [
            Fold { start: 0, len: 97 },
            Fold {
                start: 105,
                len: 96
            }
        ]
    );
    let shown = doc.shown(&HashSet::new());
    assert_eq!(shown.len(), 1 + 3 + 2 + 3 + 1);
    assert_eq!(shown[0], Shown::Fold(0));
    // The first fold opened: its 97 lines are drawn.
    let open: HashSet<u32> = [0].into();
    assert_eq!(doc.shown(&open).len(), 97 + 3 + 2 + 3 + 1);
}

#[test]
fn short_unchanged_runs_stay_open() {
    let doc = one("a\nb\nc\nd\ne\nf\n", "a\nb\nc\nX\ne\nf\n");
    assert!(doc.folds.is_empty());
}

#[test]
fn input_past_the_limit_is_not_compared() {
    let big = "x\n".repeat(MAX_INPUT_LINES);
    let input = DiffInput {
        hunks: vec![HunkInput {
            old: big.clone(),
            new: big,
            new_start: None,
        }],
    };
    assert!(matches!(
        compute(&input, &AtomicBool::new(false)),
        Err(DiffError::TooLarge { .. })
    ));
}

#[test]
fn a_cancelled_comparison_stops() {
    let input = DiffInput {
        hunks: vec![HunkInput {
            old: "a\n".to_owned(),
            new: "b\n".to_owned(),
            new_start: None,
        }],
    };
    assert_eq!(
        compute(&input, &AtomicBool::new(true)).err(),
        Some(DiffError::Cancelled)
    );
}

#[test]
fn numbers_come_from_a_numbered_result() {
    let result = "The file a.rs has been updated. Here's the result of running `cat -n`:\n    40\u{2192}fn a() {\n    41\u{2192}    two();\n    42\u{2192}}\n";
    let input = DiffInput::from_edit(
        &json!({ "file_path": "a.rs", "old_string": "    one();\n", "new_string": "    two();\n" }),
        Some(result),
    );
    assert_eq!(input.as_ref().and_then(|i| i.hunks[0].new_start), Some(41));
    // Numbered from the first line on.
    let result = "    40\u{2192}fn a() {\n    41\u{2192}    two();\n    42\u{2192}}\n";
    let input = DiffInput::from_edit(
        &json!({ "file_path": "a.rs", "old_string": "    one();\n", "new_string": "    two();\n" }),
        Some(result),
    )
    .unwrap_or_default();
    assert_eq!(input.hunks[0].new_start, Some(41));
    let doc = compute(&input, &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(doc.numbered());
    assert_eq!(doc.numbers(&doc.lines[0]), (Some(41), None));
    assert_eq!(doc.numbers(&doc.lines[1]), (None, Some(41)));
    // Today's results say only that the file changed: no numbers.
    let input = DiffInput::from_edit(
        &json!({ "file_path": "a.rs", "old_string": "a", "new_string": "b" }),
        Some("The file a.rs has been updated successfully."),
    )
    .unwrap_or_default();
    let doc = compute(&input, &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(!doc.numbered());
}

#[test]
fn old_numbers_shift_by_what_earlier_hunks_added() {
    let hunks = vec![
        HunkInput {
            old: "a\n".to_owned(),
            new: "a\nb\nc\n".to_owned(),
            new_start: Some(10),
        },
        HunkInput {
            old: "x\n".to_owned(),
            new: "y\n".to_owned(),
            new_start: Some(50),
        },
    ];
    assert_eq!(old_starts(&hunks), [Some(10), Some(48)]);
}

#[test]
fn an_argument_the_engine_cut_is_flagged() {
    let doc = one("a\n…[70000 bytes cut]…\nb\n", "a\nb\n");
    assert!(doc.cut);
    assert!(!one("a\n", "b\n").cut);
}

#[test]
fn a_five_thousand_line_diff_is_quick() {
    let old: String = (0..5000)
        .map(|n| format!("    let value_{n} = compute({n});\n"))
        .collect();
    let new: String = (0..5000)
        .map(|n| {
            if n % 50 == 0 {
                format!("    let value_{n} = compute_twice({n});\n")
            } else {
                format!("    let value_{n} = compute({n});\n")
            }
        })
        .collect();
    let started = Instant::now();
    let doc = one(&old, &new);
    let took = started.elapsed();
    assert_eq!((doc.added, doc.removed), (100, 100));
    assert!(took < Duration::from_secs(2), "{took:?}");
}

#[test]
fn the_widest_drawn_row_sets_the_width_even_when_a_wider_one_is_folded() {
    let mut old = String::from("x\n");
    old.push_str(&"short\n".repeat(3));
    old.push_str("a changed line that is fairly wide\n");
    old.push_str(&"short\n".repeat(3));
    // Unchanged and folded: the widest line of all.
    old.push_str(
        &"an unchanged line much wider than the changed one, hidden in a fold\n".repeat(10),
    );
    let new = old.replace(
        "a changed line that is fairly wide",
        "a changed line that is fairly wide!",
    );
    let doc = one(&old, &new);
    let shown = doc.shown(&HashSet::new());
    let widest = doc.widest_row(&shown, shown.len());
    match shown.get(widest) {
        Some(Shown::Line(at)) => {
            assert!(
                doc.text(&doc.lines[*at as usize])
                    .starts_with("a changed line")
            );
        }
        other => panic!("row {widest}: {other:?}"),
    }
}

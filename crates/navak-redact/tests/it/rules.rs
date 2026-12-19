//! Loading rule files and known values.

use crate::common;

use common::*;
use navak_redact::{KnownSecrets, Lang, Redactor, Rules, RulesError};

#[test]
fn a_broken_expression_names_the_rule() {
    let err = Rules::from_toml("[[rule]]\nid = \"bad\"\nregex = '''(unclosed'''\n").unwrap_err();
    assert!(
        matches!(err, RulesError::Regex { ref rule, .. } if rule == "bad"),
        "{err}"
    );
}

#[test]
fn a_repeated_id_is_refused() {
    let file = "[[rule]]\nid = \"a\"\nregex = 'x'\n[[rule]]\nid = \"a\"\nregex = 'y'\n";
    assert!(matches!(Rules::from_toml(file), Err(RulesError::Id(_))));
}

#[test]
fn a_missing_secret_group_is_refused() {
    let file = "[[rule]]\nid = \"a\"\nregex = 'x(y)'\nsecret_group = 2\n";
    assert!(matches!(
        Rules::from_toml(file),
        Err(RulesError::NoGroup { .. })
    ));
}

#[test]
fn an_unknown_field_is_refused() {
    let file = "[[rule]]\nid = \"a\"\nregex = 'x'\nsecretGroup = 1\n";
    assert!(matches!(Rules::from_toml(file), Err(RulesError::Format(_))));
}

#[test]
fn owner_rules_add_to_the_builtin_ones() {
    let mut rules = Rules::builtin().unwrap();
    let before = rules.len();
    rules
        .extend_from_toml(
            "[[rule]]\nid = \"acme-key\"\nregex = '''\\b(acme_[a-z0-9]{12})\\b'''\nkeywords = [\"acme_\"]\n",
        )
        .unwrap();
    assert_eq!(rules.len(), before + 1);
    let r = Redactor::new(rules, KnownSecrets::new(), Lang::Ru);
    let key = cat(&[
        "ac",
        "me_",
        &rnd(1, 12, "abcdefghijklmnopqrstuvwxyz0123456789"),
    ]);
    let out = r.redact(&format!("ключ {key}"));
    assert_eq!(out.text, "ключ ‹секрет: acme-key›");
}

#[test]
fn owner_rules_allowlist_and_known_values_stay_local_to_the_owner() {
    let mut rules = Rules::builtin().unwrap();
    let existing = redactor();
    let team_value = format!("team_{}", rnd(4, 12, ALNUM));
    let relay = format!("skr1_{}", rnd(5, 64, HEX));
    let known = format!("made-up-{}", rnd(6, 12, ALNUM));
    let input = format!("{team_value} {relay} {known}");
    rules
        .extend_from_toml(
            r#"
[allowlist]
regexes = ['^skr1_']
[[rule]]
id = 'team-value'
regex = 'team_[A-Za-z0-9]{12}'
keywords = ['team_']
"#,
        )
        .unwrap();

    let owner = Redactor::new(rules, KnownSecrets::from_values([known.as_str()]), Lang::En);
    assert_eq!(
        owner.redact(&input).text,
        format!("‹secret: team-value› {relay} ‹secret: known-secret›")
    );
    for other in [existing, redactor()] {
        assert_eq!(
            other.redact(&input).text,
            format!("{team_value} ‹secret: navak-relay-token› {known}")
        );
    }
}

#[test]
fn a_failed_extension_leaves_the_rules_as_they_were() {
    let mut rules = Rules::builtin().unwrap();
    let before = rules.len();
    let err = rules
        .extend_from_toml("[[rule]]\nid = \"jwt\"\nregex = 'x'\n")
        .unwrap_err();
    assert!(matches!(err, RulesError::Id(_)));
    assert_eq!(rules.len(), before);
}

#[test]
fn known_values_do_not_show_in_debug_output() {
    let value = rnd(2, 20, ALNUM);
    let known = KnownSecrets::from_values([value.clone(), "abc".to_owned()]);
    let shown = format!("{known:?}");
    assert!(!shown.contains(&value), "{shown}");
    assert_eq!(known.len(), 1);
    assert_eq!(known.ignored(), 1);
    let r = Redactor::new(Rules::builtin().unwrap(), known, Lang::En);
    assert!(!format!("{r:?}").contains(&value));
}

#[test]
fn the_label_holds_no_length_or_characters_of_the_secret() {
    let r = redactor();
    let token = cat(&["gh", "p_", &rnd(3, 36, ALNUM)]);
    let out = r.redact(&token);
    assert_eq!(out.text, "‹secret: github-token›");
    assert_eq!(out.spans[0].range, 0..token.len());
}

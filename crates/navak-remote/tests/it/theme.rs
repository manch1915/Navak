use navak_core::appearance::{ThemeRecord, ThemeStamp, UiTheme};
use navak_remote::{
    MachineId,
    sync::MAX_DRIFT,
    theme::{LookEdit, ThemeError, appearance_path, edit, exchange},
};
use serde_json::{Value, json};
use std::sync::Barrier;

const MACHINE: &str = "11223344-5566-4788-99aa-bbccddeeff00";
const PEER: &str = "ff223344-5566-4788-99aa-bbccddeeff00";

#[test]
fn legacy_fields_survive_import_replay_and_local_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = appearance_path(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let machine = MachineId(MACHINE.into());
    let original =
        json!({"theme":"light","accent":"navak","future":{"private":"local"},"version":1});
    std::fs::write(&path, original.to_string()).unwrap();
    let legacy = exchange(&path, &machine, None, 100).unwrap().unwrap();
    assert_eq!(
        (legacy.theme, legacy.stamp.wall, legacy.stamp.counter),
        (UiTheme::Light, 0, 0)
    );
    let mut extended: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    extended["skiff_theme_clock"]["future_note"] = json!("private extension");
    std::fs::write(&path, extended.to_string()).unwrap();
    let record = ThemeRecord {
        theme: UiTheme::System,
        stamp: ThemeStamp {
            wall: 90,
            counter: u32::MAX,
            machine: PEER.parse().unwrap(),
        },
    };
    assert_eq!(
        exchange(&path, &machine, Some(record), 100).unwrap(),
        Some(record)
    );
    let bytes = std::fs::read(&path).unwrap();
    for stale in [None, Some(legacy), Some(record)] {
        assert_eq!(exchange(&path, &machine, stale, 100).unwrap(), Some(record));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    edit(
        &path,
        LookEdit {
            theme: Some(UiTheme::Dark),
            ..Default::default()
        },
        80,
    )
    .unwrap();
    let latest = exchange(&path, &machine, None, 100).unwrap().unwrap();
    assert_eq!((latest.stamp.wall, latest.stamp.counter), (91, 0));
    assert_eq!(latest.stamp.machine.to_string(), MACHINE);
    let doc: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(doc["theme"], "dark");
    assert_eq!(doc["accent"], original["accent"]);
    assert_eq!(doc["future"], original["future"]);
    assert_eq!(doc["skiff_theme_clock"]["future_note"], "private extension");
}

#[test]
fn concurrent_writers_keep_each_local_tick_and_unrelated_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = appearance_path(dir.path());
    let start = Barrier::new(10);
    let machine = MachineId(MACHINE.into());
    assert_eq!(exchange(&path, &machine, None, 42).unwrap(), None);
    std::thread::scope(|scope| {
        for n in 0..10 {
            let (path, start) = (&path, &start);
            scope.spawn(move || {
                start.wait();
                let change = match n {
                    8 => LookEdit {
                        accent: Some("violet"),
                        ..Default::default()
                    },
                    9 => LookEdit {
                        tint: Some("warm"),
                        ..Default::default()
                    },
                    _ => LookEdit {
                        theme: Some(UiTheme::Light),
                        ..Default::default()
                    },
                };
                edit(path, change, 42).unwrap();
            });
        }
    });
    let current = exchange(&path, &machine, None, 42).unwrap().unwrap();
    assert_eq!((current.stamp.wall, current.stamp.counter), (42, 7));
    let doc: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(doc["accent"], "violet");
    assert_eq!(doc["tint"], "warm");
}

#[test]
fn invalid_imports_and_broken_json_leave_existing_bytes_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = appearance_path(dir.path());
    let machine = MachineId(MACHINE.into());
    edit(
        &path,
        LookEdit {
            theme: Some(UiTheme::Dark),
            ..Default::default()
        },
        50,
    )
    .unwrap();
    let mut record = exchange(&path, &machine, None, 50).unwrap().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    record.theme = UiTheme::Light;
    assert!(matches!(
        exchange(&path, &machine, Some(record), 50),
        Err(ThemeError::Conflict)
    ));
    record.stamp.wall = 51 + MAX_DRIFT;
    assert!(matches!(
        exchange(&path, &machine, Some(record), 50),
        Err(ThemeError::Future)
    ));
    assert_eq!(bytes, std::fs::read(&path).unwrap());
    std::fs::write(&path, b"{").unwrap();
    assert!(matches!(
        exchange(&path, &machine, None, 50),
        Err(ThemeError::InvalidFile)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"{");
}

#[test]
fn an_explicit_local_choice_recovers_a_truncated_file_after_an_import_refuses_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = appearance_path(dir.path());
    let parent = path.parent().unwrap();
    std::fs::create_dir_all(parent).unwrap();
    let torn = br#"{"version":1,"theme":"dar"#;
    std::fs::write(&path, torn).unwrap();
    let machine = MachineId(MACHINE.into());
    let peer = ThemeRecord {
        theme: UiTheme::Dark,
        stamp: ThemeStamp {
            wall: 20,
            counter: 0,
            machine: PEER.parse().unwrap(),
        },
    };
    assert!(matches!(
        exchange(&path, &machine, Some(peer), 20),
        Err(ThemeError::InvalidFile)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), torn);
    let existing = parent.join("appearance-damaged-existing.json");
    std::fs::write(&existing, b"previous recovery").unwrap();

    edit(
        &path,
        LookEdit {
            theme: Some(UiTheme::Light),
            ..Default::default()
        },
        21,
    )
    .unwrap();
    let file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(file["version"], 1);
    assert_eq!(file["theme"], "light");
    let saved = exchange(&path, &machine, None, 22).unwrap().unwrap();
    assert_eq!((saved.theme, saved.stamp.wall), (UiTheme::Light, 21));
    assert_eq!(std::fs::read(existing).unwrap(), b"previous recovery");
    assert!(std::fs::read_dir(parent).unwrap().flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with("appearance-damaged-")
            && std::fs::read(entry.path()).unwrap() == torn
    }));
}

#[test]
fn a_damaged_machine_id_cannot_escape_and_local_repair_keeps_the_rest_of_the_object() {
    let home = tempfile::tempdir().unwrap();
    let path = appearance_path(home.path());
    let machine = MachineId(MACHINE.into());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    for bad_id in [
        "11223344-5566-1788-99aa-bbccddeeff00",
        "11223344-5566-4788-99AA-BBCCDDEEFF00",
        "11223344-5566-4788-19aa-bbccddeeff00",
    ] {
        let previous = json!({"version":1, "theme":"light","tint":"warm","accent":"rose","extra":[4],
            "skiff_theme_clock":{"theme":"light","wall":20,"counter":1,"machine":bad_id,"extension":true}});
        let bytes = previous.to_string();
        std::fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            exchange(&path, &machine, None, 21),
            Err(ThemeError::InvalidFile)
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
        edit(
            &path,
            LookEdit {
                theme: Some(UiTheme::Dark),
                ..Default::default()
            },
            22,
        )
        .unwrap();
        let record = exchange(&path, &machine, None, 23).unwrap().unwrap();
        assert_eq!(record.theme, UiTheme::Dark);
        assert_eq!(record.stamp.machine.to_string(), MACHINE);
        assert_eq!(
            serde_json::from_value::<ThemeRecord>(json!(record)).unwrap(),
            record
        );
        let doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for key in ["accent", "tint", "extra"] {
            assert_eq!(doc[key], previous[key]);
        }
        assert_eq!(doc["skiff_theme_clock"]["extension"], true);
    }
}

#[test]
fn color_choices_converge_per_key_and_never_publish_other_settings() {
    use navak_remote::theme::{Accent, Colors, Tint, exchange_appearance};
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let a = appearance_path(a.path());
    let b = appearance_path(b.path());
    let me = MachineId(MACHINE.into());
    let peer = MachineId(PEER.into());
    std::fs::create_dir_all(a.parent().unwrap()).unwrap();
    std::fs::write(
        &a,
        r#"{"version":1,"accent":"navak","private_note":"fixture-private-only"}"#,
    )
    .unwrap();
    edit(
        &a,
        LookEdit {
            tint: Some("warm"),
            ..Default::default()
        },
        100,
    )
    .unwrap();
    edit(
        &b,
        LookEdit {
            accent: Some("teal"),
            theme: Some(UiTheme::Light),
            ..Default::default()
        },
        99,
    )
    .unwrap();
    let old = exchange(&a, &me, None, 110).unwrap();
    assert_eq!(old, None);
    let (first_theme, first) = exchange_appearance(&a, &me, None, Colors::default(), 110).unwrap();
    assert_eq!(first.accent.unwrap().value, Accent::Iris);
    assert_eq!(first.accent.unwrap().stamp.wall, 0);
    assert_eq!(first.tint.unwrap().stamp.wall, 100);
    let (chosen_theme, chosen) = exchange_appearance(&b, &peer, first_theme, first, 110).unwrap();
    assert_eq!(chosen.accent.unwrap().value, Accent::Teal);
    assert_eq!(chosen.tint.unwrap().value, Tint::Warm);
    assert_eq!(
        exchange_appearance(&a, &me, chosen_theme, chosen, 110).unwrap(),
        (chosen_theme, chosen)
    );
    let doc: Value = serde_json::from_slice(&std::fs::read(&a).unwrap()).unwrap();
    assert_eq!(doc["private_note"], "fixture-private-only");
    assert!(
        !serde_json::to_string(&chosen)
            .unwrap()
            .contains("fixture-private")
    );
    let before = std::fs::read(&a).unwrap();
    assert_eq!(
        exchange_appearance(&a, &me, first_theme, first, 112).unwrap(),
        (chosen_theme, chosen)
    );
    assert_eq!(std::fs::read(&a).unwrap(), before);
    // A conflict in the last field also cancels an otherwise newer accent.
    let mut bad = chosen;
    bad.tint.as_mut().unwrap().value = Tint::Graphite;
    bad.accent.as_mut().unwrap().value = Accent::Green;
    bad.accent.as_mut().unwrap().stamp.wall += 1;
    assert!(matches!(
        exchange_appearance(&a, &me, None, bad, 113),
        Err(ThemeError::Conflict)
    ));
    assert_eq!(std::fs::read(&a).unwrap(), before);
}

#[test]
fn theme_only_links_leave_color_clocks_and_unknown_local_values_alone() {
    use navak_remote::theme::{Accent, Colors, Stamped, exchange_appearance};
    let home = tempfile::tempdir().unwrap();
    let path = appearance_path(home.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = r#"{"theme":"dark","accent":"future-custom","skiff_accent_clock":{"future":2},"tint":"neutral","future":"private"}"#;
    std::fs::write(&path, original).unwrap();
    let me = MachineId(MACHINE.into());
    let theme = exchange(&path, &me, None, 5).unwrap();
    let disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(disk.get("skiff_tint_clock").is_none());
    assert_eq!(disk["skiff_accent_clock"], json!({"future": 2}));
    edit(
        &path,
        LookEdit {
            tint: Some("neutral"),
            ..Default::default()
        },
        6,
    )
    .unwrap();
    let colors = Colors {
        accent: Some(Stamped {
            value: Accent::Rose,
            stamp: ThemeStamp {
                wall: 6,
                counter: 0,
                machine: PEER.parse().unwrap(),
            },
        }),
        tint: None,
    };
    let (_, exported) = exchange_appearance(&path, &me, theme, colors, 7).unwrap();
    assert!(exported.accent.is_none());
    let disk: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(disk["accent"], "future-custom");
    assert_eq!(disk["skiff_accent_clock"], json!({"future":2}));
    assert_eq!(disk["future"], "private");
}

#[test]
fn explicit_colour_choice_advances_readable_old_time_after_clock_rollback() {
    use navak_remote::theme::{Accent, Colors, Stamped, exchange_appearance};
    let dir = tempfile::tempdir().unwrap();
    let path = appearance_path(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let previous = Stamped {
        value: Accent::Teal,
        stamp: ThemeStamp {
            wall: 100,
            counter: 7,
            machine: PEER.parse().unwrap(),
        },
    };
    let file = json!({"accent":"future-custom","skiff_accent_clock":{"accent":"teal","wall":100,"counter":7,"machine":PEER,"extra":123}});
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    let who = MachineId(MACHINE.into());
    let (_, opaque) = exchange_appearance(&path, &who, None, Colors::default(), 99).unwrap();
    assert!(opaque.accent.is_none());
    edit(
        &path,
        LookEdit {
            accent: Some("rose"),
            ..Default::default()
        },
        99,
    )
    .unwrap();
    let (_, result) = exchange_appearance(
        &path,
        &who,
        None,
        Colors {
            accent: Some(previous),
            tint: None,
        },
        99,
    )
    .unwrap();
    let chosen = result.accent.unwrap();
    assert_eq!(chosen.value, Accent::Rose);
    assert_eq!((chosen.stamp.wall, chosen.stamp.counter), (100, 8));
    assert_eq!(chosen.stamp.machine.to_string(), MACHINE);
    let doc: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(doc["skiff_accent_clock"]["extra"], 123);
}

#[test]
fn replacing_an_opaque_colour_clock_keeps_its_original_bytes_in_a_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = appearance_path(dir.path());
    let folder = path.parent().unwrap();
    std::fs::create_dir_all(folder).unwrap();
    let bytes = br#"{"accent":"future","skiff_accent_clock":{"future":2},"private":"local"}"#;
    std::fs::write(&path, bytes).unwrap();
    edit(
        &path,
        LookEdit {
            accent: Some("green"),
            ..Default::default()
        },
        17,
    )
    .unwrap();
    let backups: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(Result::unwrap)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("appearance-damaged-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read(backups[0].path()).unwrap(), bytes);
    let doc: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(doc["accent"], "green");
    assert_eq!(doc["skiff_accent_clock"]["wall"], 17);
    assert_eq!(doc["skiff_accent_clock"]["future"], 2);
    assert_eq!(doc["private"], "local");
}

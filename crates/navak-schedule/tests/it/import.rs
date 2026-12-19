//! Reading Claude Desktop's scheduled tasks from made-up folders.

#![allow(clippy::unwrap_used, reason = "test helpers")]

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use navak_schedule::import::{
    ImportAction, ImportError, ImportKey, ImportSources, MAX_TASK_FILE_BYTES, Note, ScheduleSource,
    SkipReason, TASKS_DIR, claude_config_dir, desktop_data_dirs, plan_import, read_candidates,
};

const SECRET: &str = "secret-prompt-text-7f3a";

fn task(config: &Path, folder: &str, contents: &[u8]) {
    let dir = config.join(TASKS_DIR).join(folder);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), contents).unwrap();
}

fn desktop_state(data: &Path, account: &str, json: &str) {
    let dir = data.join("claude-code-sessions").join(account).join("org");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("scheduled-tasks.json"), json).unwrap();
}

fn read(config: &Path, data: &[PathBuf]) -> navak_schedule::import::ImportReport {
    read_candidates(&ImportSources {
        config_dir: config,
        desktop_data_dirs: data,
        time_zone: "Asia/Yerevan",
    })
    .unwrap()
}

#[test]
fn an_ordinary_task_with_a_desktop_schedule_is_read_in_full() {
    let config = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    task(
        config.path(),
        "daily-pack",
        b"---\nname: daily-pack\ndescription: Collect the daily pack\n---\n\nDo the thing.\n",
    );
    desktop_state(
        data.path(),
        "acc",
        r#"{"scheduledTasks":[{"id":"daily-pack","cronExpression":"0 9 * * 1-5",
            "cwd":"C:\\work","enabled":true,"permissionMode":"auto"}]}"#,
    );
    let report = read(config.path(), &[data.path().to_path_buf()]);
    assert_eq!(
        report.schedule_source,
        ScheduleSource::Undocumented {
            files: 1,
            unreadable: 0
        }
    );
    let [c] = report.candidates.as_slice() else {
        panic!("{report:?}")
    };
    assert_eq!(c.name, "daily-pack");
    assert_eq!(c.description.as_deref(), Some("Collect the daily pack"));
    assert_eq!(c.prompt, "Do the thing.");
    let schedule = c.schedule.as_ref().unwrap();
    assert_eq!(schedule.expression(), "0 9 * * 1-5");
    assert_eq!(schedule.time_zone(), "Asia/Yerevan");
    assert_eq!(c.cwd.as_deref(), Some(Path::new("C:\\work")));
    assert!(c.enabled);
    assert_eq!(c.notes, vec![Note::UndocumentedSource]);
    assert!(!c.needs_manual_setup());
}

#[test]
fn without_desktop_state_a_task_comes_in_off_and_asks_for_a_schedule() {
    let config = tempfile::tempdir().unwrap();
    task(
        config.path(),
        "t",
        b"---\nname: t\ndescription: d\n---\nbody",
    );
    let report = read(config.path(), &[]);
    assert_eq!(report.schedule_source, ScheduleSource::NotFound);
    let c = &report.candidates[0];
    assert_eq!(
        (c.schedule.is_none(), c.cwd.is_none(), c.enabled),
        (true, true, false)
    );
    assert!(c.notes.contains(&Note::ScheduleNotFound));
    assert!(c.needs_manual_setup());
}

#[test]
fn a_file_without_header_with_bom_and_crlf_is_the_prompt() {
    let config = tempfile::tempdir().unwrap();
    task(
        config.path(),
        "plain",
        "\u{feff}Line one\r\nLine two\r\n".as_bytes(),
    );
    let report = read(config.path(), &[]);
    let c = &report.candidates[0];
    assert_eq!(c.name, "plain");
    assert_eq!(c.prompt, "Line one\nLine two");
    assert!(c.notes.contains(&Note::NoHeader));
    assert!(c.notes.contains(&Note::NameFromFolder));
}

#[test]
fn a_header_with_bom_and_crlf_is_read() {
    let config = tempfile::tempdir().unwrap();
    task(
        config.path(),
        "crlf",
        "\u{feff}---\r\nname: crlf-task\r\ndescription: d\r\n---\r\nbody\r\n".as_bytes(),
    );
    let c = &read(config.path(), &[]).candidates[0];
    assert_eq!(c.name, "crlf-task");
    assert_eq!(c.prompt, "body");
    assert!(!c.notes.contains(&Note::NoHeader));
}

#[test]
fn broken_yaml_and_empty_files_still_import() {
    let config = tempfile::tempdir().unwrap();
    task(
        config.path(),
        "broken",
        b"---\nname: [unclosed\n: nothing\ndescription: \"open\n---\nbody",
    );
    task(config.path(), "empty", b"");
    task(config.path(), "unclosed", b"---\nname: x\nbody");
    let report = read(config.path(), &[]);
    assert_eq!(report.candidates.len(), 3, "{report:?}");
    let broken = &report.candidates[0];
    assert_eq!(broken.folder, "broken");
    assert!(broken.notes.contains(&Note::BrokenHeaderLines));
    assert_eq!(broken.prompt, "body");
    let empty = &report.candidates[1];
    assert!(empty.notes.contains(&Note::EmptyPrompt));
    let unclosed = &report.candidates[2];
    assert!(unclosed.notes.contains(&Note::UnclosedHeader));
    assert_eq!(unclosed.name, "unclosed");
}

#[test]
fn a_huge_or_binary_file_is_skipped_without_its_text() {
    let config = tempfile::tempdir().unwrap();
    let big = vec![b'a'; usize::try_from(MAX_TASK_FILE_BYTES).unwrap() + 1];
    task(config.path(), "big", &big);
    task(config.path(), "bin", &[0, 159, 146, 150, 0, 0, 1]);
    task(config.path(), "ok", b"fine");
    fs::create_dir_all(config.path().join(TASKS_DIR).join("no-file")).unwrap();
    let report = read(config.path(), &[]);
    assert_eq!(report.candidates.len(), 1);
    let reasons: Vec<_> = report
        .skipped
        .iter()
        .map(|s| (s.folder.as_str(), s.reason))
        .collect();
    assert_eq!(
        reasons,
        vec![
            (
                "big",
                SkipReason::TooLarge {
                    len: MAX_TASK_FILE_BYTES + 1
                }
            ),
            ("bin", SkipReason::NotText),
            ("no-file", SkipReason::NoTaskFile),
        ]
    );
}

#[test]
fn a_task_folder_that_is_a_junction_out_of_the_tasks_folder_is_not_read() {
    let config = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("SKILL.md"), SECRET).unwrap();
    task(config.path(), "real", b"inside");
    navak_win::junction::create(
        &config.path().join(TASKS_DIR).join("escape"),
        outside.path(),
    )
    .unwrap();
    let report = read(config.path(), &[]);
    assert_eq!(report.candidates.len(), 1);
    assert_eq!(report.candidates[0].prompt, "inside");
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].reason, SkipReason::Link);
    assert!(!format!("{report:?}").contains(SECRET));
}

#[test]
fn a_tasks_folder_reached_through_a_junction_is_refused() {
    let config = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(outside.path().join("t")).unwrap();
    fs::write(outside.path().join("t").join("SKILL.md"), SECRET).unwrap();
    navak_win::junction::create(&config.path().join(TASKS_DIR), outside.path()).unwrap();
    let err = read_candidates(&ImportSources {
        config_dir: config.path(),
        desktop_data_dirs: &[],
        time_zone: "UTC",
    })
    .unwrap_err();
    assert!(matches!(err, ImportError::TasksDir(_)));
    assert!(!err.to_string().contains(SECRET));
}

#[test]
fn a_desktop_state_file_behind_a_junction_is_not_read() {
    let config = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    task(config.path(), "t", b"body");
    desktop_state(
        outside.path(),
        "acc",
        r#"{"scheduledTasks":[{"id":"t","cronExpression":"0 9 * * *","enabled":true}]}"#,
    );
    fs::create_dir_all(data.path().join("claude-code-sessions")).unwrap();
    navak_win::junction::create(
        &data.path().join("claude-code-sessions").join("acc"),
        &outside.path().join("claude-code-sessions").join("acc"),
    )
    .unwrap();
    let report = read(config.path(), &[data.path().to_path_buf()]);
    assert_eq!(report.schedule_source, ScheduleSource::NotFound);
    assert!(report.candidates[0].schedule.is_none());
}

#[test]
fn cyrillic_folder_and_name_are_kept() {
    let config = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    task(
        config.path(),
        "сводка-почты",
        "---\nname: Сводка почты\ndescription: Утренняя сводка\n---\nСобери письма.".as_bytes(),
    );
    desktop_state(
        data.path(),
        "acc",
        r#"{"scheduledTasks":[{"id":"сводка-почты","cronExpression":"30 8 * * *","cwd":"C:\\почта","enabled":false}]}"#,
    );
    let c = &read(config.path(), &[data.path().to_path_buf()]).candidates[0];
    assert_eq!(c.folder, "сводка-почты");
    assert_eq!(c.name, "Сводка почты");
    assert_eq!(c.prompt, "Собери письма.");
    assert_eq!(c.schedule.as_ref().unwrap().expression(), "30 8 * * *");
    assert!(!c.enabled);
}

#[test]
fn unknown_or_odd_schedule_fields_leave_the_schedule_to_be_set_by_hand() {
    let config = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for name in ["odd", "invalid", "missing", "absent"] {
        task(config.path(), name, b"body");
    }
    desktop_state(
        data.path(),
        "acc",
        r#"{"version":9,"scheduledTasks":[
            {"id":"odd","schedule":{"kind":"rrule"},"cronExpression":{"rrule":"FREQ=DAILY"},"cwd":7,"enabled":"on"},
            {"id":"invalid","cronExpression":"every morning","cwd":"C:\\w","enabled":true},
            {"id":"missing","cwd":"C:\\w","enabled":true,"newField":[1,2]}
        ]}"#,
    );
    let report = read(config.path(), &[data.path().to_path_buf()]);
    let by = |f: &str| report.candidates.iter().find(|c| c.folder == f).unwrap();

    let odd = by("odd");
    assert!(odd.notes.contains(&Note::ScheduleUnreadable));
    assert!(odd.notes.contains(&Note::EnabledUnknown));
    assert!(odd.notes.contains(&Note::CwdNotFound));
    let invalid = by("invalid");
    assert!(invalid.notes.contains(&Note::ScheduleInvalid));
    assert!(!invalid.enabled, "no schedule, so off");
    let missing = by("missing");
    assert!(missing.notes.contains(&Note::ScheduleNotFound));
    assert_eq!(missing.cwd.as_deref(), Some(Path::new("C:\\w")));
    let absent = by("absent");
    assert!(!absent.notes.contains(&Note::UndocumentedSource));
    assert!(absent.notes.contains(&Note::ScheduleNotFound));
    for c in &report.candidates {
        assert!(c.schedule.is_none() && !c.enabled && c.needs_manual_setup());
    }
}

#[test]
fn an_unreadable_state_file_is_counted_and_tasks_still_import() {
    let config = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    task(config.path(), "t", b"body");
    desktop_state(data.path(), "acc", "{ not json");
    let report = read(config.path(), &[data.path().to_path_buf()]);
    assert_eq!(
        report.schedule_source,
        ScheduleSource::Undocumented {
            files: 1,
            unreadable: 1
        }
    );
    assert!(report.candidates[0].notes.contains(&Note::ScheduleNotFound));
}

#[test]
fn differing_records_in_two_accounts_are_not_guessed() {
    let config = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    task(config.path(), "t", b"body");
    desktop_state(
        data.path(),
        "a",
        r#"{"scheduledTasks":[{"id":"t","cronExpression":"0 9 * * *"}]}"#,
    );
    desktop_state(
        data.path(),
        "b",
        r#"{"scheduledTasks":[{"id":"t","cronExpression":"0 10 * * *"}]}"#,
    );
    let c = &read(config.path(), &[data.path().to_path_buf()]).candidates[0];
    assert!(c.notes.contains(&Note::ScheduleAmbiguous));
    assert!(c.schedule.is_none());
}

#[test]
fn a_second_import_of_the_same_task_does_not_duplicate() {
    let config = tempfile::tempdir().unwrap();
    task(config.path(), "a", b"---\nname: a\n---\nsame");
    task(config.path(), "b", b"---\nname: b\n---\nother");
    let candidates = read(config.path(), &[]).candidates;

    let first = plan_import(&candidates, &[]);
    let keys: Vec<ImportKey> = first
        .iter()
        .filter_map(|a| match a {
            ImportAction::Create(t) => Some(t.key.clone()),
            ImportAction::AlreadyImported { .. } => None,
        })
        .collect();
    assert_eq!(keys.len(), 2);
    assert!(first.iter().all(|a| match a {
        ImportAction::Create(t) => !t.enabled,
        ImportAction::AlreadyImported { .. } => false,
    }));

    let again = plan_import(&candidates, &keys);
    assert!(
        again
            .iter()
            .all(|a| matches!(a, ImportAction::AlreadyImported { .. }))
    );

    // A changed prompt is a new task; the same task twice in one batch is one.
    task(config.path(), "a", b"---\nname: a\n---\nchanged");
    let changed = read(config.path(), &[]).candidates;
    let actions = plan_import(&changed, &keys);
    assert!(matches!(&actions[0], ImportAction::Create(t) if t.name == "a"));
    let twice = plan_import(&[changed[1].clone(), changed[1].clone()], &[]);
    assert!(matches!(twice[1], ImportAction::AlreadyImported { .. }));
}

#[test]
fn debug_output_never_shows_the_prompt() {
    let config = tempfile::tempdir().unwrap();
    task(
        config.path(),
        "t",
        format!("---\nname: t\n---\n{SECRET}").as_bytes(),
    );
    let candidates = read(config.path(), &[]).candidates;
    assert!(!format!("{candidates:?}").contains(SECRET));
    assert!(!format!("{:?}", plan_import(&candidates, &[])).contains(SECRET));
}

#[test]
fn a_missing_tasks_folder_is_an_empty_report() {
    let config = tempfile::tempdir().unwrap();
    let report = read(config.path(), &[]);
    assert!(report.candidates.is_empty() && report.skipped.is_empty());
}

#[test]
fn config_dir_follows_claude_config_dir() {
    let home = Path::new("C:\\Users\\u");
    assert_eq!(claude_config_dir(None, home), home.join(".claude"));
    assert_eq!(
        claude_config_dir(Some(OsStr::new("")), home),
        home.join(".claude")
    );
    assert_eq!(
        claude_config_dir(Some(OsStr::new("D:\\cfg")), home),
        PathBuf::from("D:\\cfg")
    );
}

#[test]
fn desktop_data_dirs_lists_only_existing_folders() {
    let app = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    assert!(desktop_data_dirs(Some(app.path()), Some(local.path())).is_empty());
    fs::create_dir_all(app.path().join("Claude")).unwrap();
    fs::create_dir_all(local.path().join("Claude-Data").join("claude_x")).unwrap();
    fs::write(local.path().join("Claude-Data").join("README.txt"), "x").unwrap();
    assert_eq!(
        desktop_data_dirs(Some(app.path()), Some(local.path())),
        vec![
            app.path().join("Claude"),
            local.path().join("Claude-Data").join("claude_x")
        ]
    );
}

#[test]
fn selected_schedules_and_conflicts_are_found_after_unrelated_desktop_records() {
    use navak_schedule::import::{MAX_TASKS, read_selected_candidates};

    let config = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    task(config.path(), "late", b"run later");
    task(config.path(), "conflict", b"needs review");
    let mut records = vec![serde_json::json!({"id":"conflict","cronExpression":"0 7 * * *"})];
    records.extend((0..MAX_TASKS).map(|n| serde_json::json!({"id":format!("other-{n}")})));
    records.push(serde_json::json!({
        "id":"late","cronExpression":"15 11 * * 2","cwd":"C:\\work","enabled":true
    }));
    records.push(serde_json::json!({"id":"conflict","cronExpression":"0 8 * * *"}));
    desktop_state(
        data.path(),
        "account",
        &serde_json::json!({"scheduledTasks":records}).to_string(),
    );

    let dirs = [data.path().to_owned()];
    let sources = ImportSources {
        config_dir: config.path(),
        desktop_data_dirs: &dirs,
        time_zone: "Asia/Yerevan",
    };
    for folders in [&[][..], &["late".to_owned(), "conflict".to_owned()][..]] {
        let report = read_selected_candidates(&sources, folders).unwrap();
        let [conflict, late] = report.candidates.as_slice() else {
            panic!("{report:?}")
        };
        assert_eq!(conflict.folder, "conflict");
        assert!(conflict.notes.contains(&Note::ScheduleAmbiguous));
        assert!(conflict.schedule.is_none() && !conflict.enabled);
        assert_eq!(late.folder, "late");
        assert_eq!(late.schedule.as_ref().unwrap().expression(), "15 11 * * 2");
        assert_eq!(late.cwd.as_deref(), Some(Path::new("C:\\work")));
        assert!(late.enabled);
    }
}

#[test]
fn selected_folder_ids_are_exact_and_independent_of_discovery() {
    use navak_schedule::import::{MAX_TASKS, read_selected_candidates};

    let config = tempfile::tempdir().unwrap();
    let path = config.path();
    for i in 0..MAX_TASKS {
        fs::create_dir_all(path.join(TASKS_DIR).join(format!("a{i:03}"))).unwrap();
    }
    task(path, "zz-one", b"---\nname: Shared\n---\nfirst");
    task(path, "zz-two", b"---\nname: Shared\n---\nsecond");
    let sources = ImportSources {
        config_dir: path,
        desktop_data_dirs: &[],
        time_zone: "UTC",
    };
    let folders = ["zz-two", "Shared", "ZZ-ONE", "zz-one", "unknown", "zz-one"].map(String::from);
    let report = read_selected_candidates(&sources, &folders).unwrap();
    assert_eq!(report.over_limit, 0);
    assert!(report.skipped.is_empty());
    let ids: Vec<_> = report
        .candidates
        .iter()
        .map(|c| c.folder.as_str())
        .collect();
    assert_eq!(ids, ["zz-one", "zz-two"]);
    assert!(
        plan_import(&report.candidates, &[])
            .iter()
            .all(|a| matches!(a, ImportAction::Create(_)))
    );

    let rejected =
        read_selected_candidates(&sources, &["../zz-one".into(), "zz-one/SKILL.md".into()])
            .unwrap();
    assert!(rejected.candidates.is_empty());
    assert_eq!(rejected.skipped.len(), 2);
    assert!(
        rejected
            .skipped
            .iter()
            .all(|s| s.reason == SkipReason::BadName)
    );
}

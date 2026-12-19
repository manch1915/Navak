//! The scheduled tasks panel without a window: the list, events, the card
//! and its checks, the schedule in words, deleting and the move from Claude
//! Desktop.

use std::time::{Duration, Instant};

use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{
    ClientError, ErrorCode, Event, ImportCandidateView, ImportScheduleSource, RpcError, RunReason,
    RunStatus, ScheduleImportPreview, ScheduleImported, ScheduleRun, ScheduleRunPage,
    ScheduleTaskDetail, ScheduleTaskList, ScheduleTaskView, ScheduleWhen, ScheduledTask,
};
use navak_schedule::Lang;

use super::form::{CronPreview, Field, FieldProblem, TaskForm};
use super::*;
use crate::engine::{PanelOp, PanelReply};
use crate::i18n::Language;

const ZONE: &str = "Asia/Yerevan";

fn task(id: i64, name: &str) -> ScheduledTask {
    ScheduledTask {
        provider: None,
        id,
        name: name.to_owned(),
        description: None,
        prompt: "Check the inbox".to_owned(),
        cron: Some("0 9 * * 1-5".to_owned()),
        time_zone: ZONE.to_owned(),
        cwd: Some("C:\\Projects\\site".to_owned()),
        agent: AgentKind::Claude,
        model: None,
        permission_mode: None,
        enabled: true,
        max_run_secs: None,
        max_turns: None,
        catch_up_days: 7,
        import_key: None,
        created_at: 0,
        updated_at: 0,
    }
}

fn view(id: i64, name: &str) -> ScheduleTaskView {
    ScheduleTaskView {
        task: task(id, name),
        when: Some(ScheduleWhen {
            ru: "каждый будний день в 09:00".to_owned(),
            en: "every weekday at 09:00".to_owned(),
        }),
        next_run_at: Some(10_000),
        running: false,
        problem: None,
        last_run: None,
    }
}

fn run(id: i64, task_id: i64, slot: i64, status: RunStatus) -> ScheduleRun {
    ScheduleRun {
        id,
        task_id,
        slot,
        last_slot: None,
        slot_count: 1,
        status,
        reason: RunReason::OnTime,
        started_at: Some(slot),
        finished_at: None,
        session_id: Some(SessionId(format!("s-{id}"))),
    }
}

/// Answers every request with `reply` picked by its operation.
fn answer(
    panel: &mut SchedulePanel,
    asks: Vec<PanelRequest>,
    mut reply: impl FnMut(&PanelOp) -> Option<PanelReply>,
) -> Vec<PanelRequest> {
    let mut next = Vec::new();
    for ask in asks {
        if let Some(r) = reply(&ask.op) {
            next.extend(panel.on_answer(ask.request, Ok(r)));
        }
    }
    next
}

/// An open panel holding `tasks`, with the first task's history read.
fn opened(tasks: Vec<ScheduleTaskView>, scheduler_enabled: bool) -> SchedulePanel {
    let mut panel = SchedulePanel::new();
    let asks = panel.open();
    let list = ScheduleTaskList {
        tasks,
        scheduler_enabled,
    };
    let next = answer(&mut panel, asks, |op| match op {
        PanelOp::ScheduleList => Some(PanelReply::ScheduleList(Box::new(list.clone()))),
        PanelOp::ScheduleRuns(_) => Some(PanelReply::ScheduleRuns(Box::default())),
        _ => None,
    });
    let tasks = panel.tasks().to_vec();
    answer(&mut panel, next, |op| match op {
        PanelOp::ScheduleGet(id) => {
            Some(PanelReply::ScheduleDetail(Box::new(ScheduleTaskDetail {
                task: tasks.iter().find(|t| t.task.id == *id)?.clone(),
                runs: Vec::new(),
            })))
        }
        _ => None,
    });
    panel
}

#[test]
fn opening_reads_the_tasks_their_last_runs_and_the_first_history() {
    let mut panel = SchedulePanel::new();
    let asks = panel.open();
    let ops: Vec<_> = asks.iter().map(|a| a.op.method()).collect();
    assert_eq!(ops, ["schedule.list", "schedule.runs"]);
    assert!(asks.iter().all(|a| SchedulePanel::owns(a.request)));
    assert!(!crate::outbox::Outbox::owns(asks[0].request));
    let latest = ScheduleRunPage {
        runs: vec![
            run(5, 1, 500, RunStatus::Done),
            run(3, 1, 300, RunStatus::Failed),
            run(4, 2, 400, RunStatus::Skipped),
        ],
        next_before: None,
    };
    let next = answer(&mut panel, asks, |op| match op {
        PanelOp::ScheduleList => Some(PanelReply::ScheduleList(Box::new(ScheduleTaskList {
            tasks: vec![view(1, "Inbox"), view(2, "Report")],
            scheduler_enabled: true,
        }))),
        PanelOp::ScheduleRuns(_) => Some(PanelReply::ScheduleRuns(Box::new(latest.clone()))),
        _ => None,
    });
    assert!(panel.read());
    assert_eq!(panel.tasks().len(), 2);
    assert_eq!(panel.last_run(1).map(|r| r.id), Some(5));
    assert_eq!(
        panel.last_run(2).map(|r| r.status),
        Some(RunStatus::Skipped)
    );
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].op, PanelOp::ScheduleGet(1));
}

#[test]
fn a_scheduler_switched_off_in_the_settings_is_told_apart_from_an_empty_list() {
    let panel = opened(vec![view(1, "Inbox")], false);
    assert!(panel.read());
    assert!(!panel.scheduler_enabled());
    let ru = &Language::Russian.strings().schedule;
    assert!(ru.scheduler_off.contains("[schedule] enabled = false"));
    let empty = opened(Vec::new(), true);
    assert!(empty.read() && empty.tasks().is_empty() && empty.scheduler_enabled());
}

#[test]
fn an_engine_without_schedules_is_said_once_and_not_asked_again() {
    let mut panel = SchedulePanel::new();
    let asks = panel.open();
    for ask in asks {
        let next = panel.on_answer(
            ask.request,
            Ok(PanelReply::ScheduleRefused(ScheduleRefusal::Unsupported)),
        );
        assert!(next.is_empty());
    }
    assert!(panel.unsupported());
    assert!(panel.problem().is_none());
}

#[test]
fn refusals_keep_the_engines_words_visible_and_short() {
    let error = ClientError::Rpc(RpcError {
        code: ErrorCode::BadRequest,
        message: format!(
            "the task's folder does not exist\u{202E}{}",
            "x".repeat(500)
        ),
    });
    let Some(ScheduleRefusal::Refused(words)) = refusal(&error) else {
        panic!("bad_request is a refusal with words");
    };
    assert!(words.starts_with("the task's folder does not exist<U+202E>"));
    assert!(words.chars().count() <= 300);
    let busy = ClientError::Rpc(RpcError {
        code: ErrorCode::Conflict,
        message: String::new(),
    });
    assert_eq!(refusal(&busy), Some(ScheduleRefusal::Busy));
}

#[test]
fn changes_add_replace_and_remove_tasks_and_the_cursor_stays_on_its_task() {
    let mut panel = opened(vec![view(1, "A"), view(3, "C")], true);
    panel.select(1);
    assert_eq!(panel.selected().map(|t| t.task.id), Some(3));
    panel.on_event(&Event::ScheduleChanged {
        task_id: 2,
        task: Some(Box::new(view(2, "B"))),
    });
    let names: Vec<_> = panel.tasks().iter().map(|t| t.task.name.as_str()).collect();
    assert_eq!(names, ["A", "B", "C"]);
    assert_eq!(panel.selected().map(|t| t.task.id), Some(3));
    let mut renamed = view(3, "C2");
    renamed.task.enabled = false;
    panel.on_event(&Event::ScheduleChanged {
        task_id: 3,
        task: Some(Box::new(renamed)),
    });
    assert_eq!(panel.selected().map(|t| t.task.name.as_str()), Some("C2"));
    let asks = panel.on_event(&Event::ScheduleChanged {
        task_id: 3,
        task: None,
    });
    assert_eq!(panel.tasks().len(), 2);
    assert_eq!(panel.selected().map(|t| t.task.id), Some(2));
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].op, PanelOp::ScheduleGet(2));
}

#[test]
fn runs_update_the_history_the_last_run_and_the_running_mark() {
    let mut panel = opened(vec![view(1, "A")], true);
    panel.on_event(&Event::ScheduleRun {
        run: Box::new(run(7, 1, 1_000, RunStatus::Running)),
        next_run_at: None,
    });
    assert!(panel.tasks()[0].running);
    assert_eq!(panel.history().map(|h| h.runs.len()), Some(1));
    let mut done = run(7, 1, 1_000, RunStatus::Done);
    done.finished_at = Some(2_000);
    panel.on_event(&Event::ScheduleRun {
        run: Box::new(done),
        next_run_at: None,
    });
    assert!(!panel.tasks()[0].running);
    assert_eq!(panel.history().map(|h| h.runs.len()), Some(1));
    assert_eq!(panel.last_run(1).map(|r| r.status), Some(RunStatus::Done));
    panel.on_event(&Event::ScheduleRun {
        run: Box::new(run(8, 1, 3_000, RunStatus::Skipped)),
        next_run_at: None,
    });
    let ids: Vec<_> = panel
        .history()
        .map(|h| h.runs.iter().map(|r| r.id).collect())
        .unwrap_or_default();
    assert_eq!(ids, [8, 7]);
    assert_eq!(panel.run_session(), Some(SessionId("s-7".to_owned())));
}

#[test]
fn a_run_past_the_next_start_reads_the_list_again() {
    let mut panel = opened(vec![view(1, "A")], true);
    let asks = panel.on_event(&Event::ScheduleRun {
        run: Box::new(run(9, 1, 10_000, RunStatus::Running)),
        next_run_at: None,
    });
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].op, PanelOp::ScheduleList);
    let again = panel.on_event(&Event::ScheduleRun {
        run: Box::new(run(9, 1, 10_000, RunStatus::Done)),
        next_run_at: None,
    });
    assert!(again.is_empty(), "one list read at a time");
}

#[test]
fn a_1_28_engine_gives_each_task_its_last_run_without_the_newest_runs_of_all() {
    let mut panel = SchedulePanel::new();
    panel.set_engine_events(true);
    let asks = panel.open();
    let ops: Vec<_> = asks.iter().map(|a| a.op.method()).collect();
    assert_eq!(ops, ["schedule.list"], "no walk through the newest runs");
    // A task whose last run is older than two hundred runs of others.
    let mut old = view(1, "Monthly");
    old.last_run = Some(run(3, 1, 300, RunStatus::Done));
    let never = view(2, "New");
    answer(&mut panel, asks, |op| match op {
        PanelOp::ScheduleList => Some(PanelReply::ScheduleList(Box::new(ScheduleTaskList {
            tasks: vec![old.clone(), never.clone()],
            scheduler_enabled: true,
        }))),
        _ => None,
    });
    assert_eq!(panel.last_run(1).map(|r| r.id), Some(3));
    assert!(panel.last_run(2).is_none());
    // A change of a task brings its last run too.
    let mut ran = view(2, "New");
    ran.last_run = Some(run(9, 2, 900, RunStatus::Skipped));
    panel.on_event(&Event::ScheduleChanged {
        task_id: 2,
        task: Some(Box::new(ran)),
    });
    assert_eq!(
        panel.last_run(2).map(|r| r.status),
        Some(RunStatus::Skipped)
    );
}

#[test]
fn a_1_28_run_brings_the_next_start_and_the_list_is_not_read_again() {
    let mut panel = SchedulePanel::new();
    panel.set_engine_events(true);
    let asks = panel.open();
    answer(&mut panel, asks, |op| match op {
        PanelOp::ScheduleList => Some(PanelReply::ScheduleList(Box::new(ScheduleTaskList {
            tasks: vec![view(1, "A")],
            scheduler_enabled: true,
        }))),
        _ => None,
    });
    // The run passes the stored next start (10 000).
    let asks = panel.on_event(&Event::ScheduleRun {
        run: Box::new(run(9, 1, 10_000, RunStatus::Running)),
        next_run_at: Some(20_000),
    });
    assert!(asks.is_empty(), "{asks:?}");
    assert_eq!(panel.tasks()[0].next_run_at, Some(20_000));
    assert!(panel.tasks()[0].running);
    // No next start: switched off or no schedule left.
    panel.on_event(&Event::ScheduleRun {
        run: Box::new(run(9, 1, 10_000, RunStatus::Done)),
        next_run_at: None,
    });
    assert_eq!(panel.tasks()[0].next_run_at, None);
    assert_eq!(panel.last_run(1).map(|r| r.status), Some(RunStatus::Done));
}

#[test]
fn statuses_and_reasons_of_a_newer_engine_read_as_unknown() {
    let json =
        r#"{"id":1,"task_id":1,"slot":0,"slot_count":1,"status":"paused","reason":"solar_flare"}"#;
    let newer: ScheduleRun = serde_json::from_str(json).expect("a newer run reads");
    assert_eq!(newer.status, RunStatus::Other);
    assert_eq!(newer.reason, RunReason::Other);
    let mut panel = opened(vec![view(1, "A")], true);
    panel.on_event(&Event::ScheduleRun {
        run: Box::new(newer.clone()),
        next_run_at: None,
    });
    assert_eq!(panel.last_run(1).map(|r| r.status), Some(RunStatus::Other));
    let ru = &Language::Russian.strings().schedule;
    assert_eq!(words::status_text(ru, newer.status), "? Неизвестный статус");
    assert_eq!(
        words::reason_text(ru, newer.reason),
        "причина более нового движка"
    );
}

#[test]
fn delete_takes_two_fresh_presses_on_the_same_task() {
    let mut panel = opened(vec![view(1, "A"), view(2, "B")], true);
    let start = Instant::now();
    assert!(panel.press_delete(false, start).is_none());
    assert!(panel.delete_armed(start));
    assert!(
        panel.press_delete(true, start).is_none(),
        "a held key is no press"
    );
    // Moving away drops the first press.
    panel.select(1);
    assert!(!panel.delete_armed(start));
    assert!(panel.press_delete(false, start).is_none());
    // Too late: the press arms again instead of deleting.
    let late = start + ARM_TIMEOUT + Duration::from_millis(1);
    assert!(panel.press_delete(false, late).is_none());
    let ask = panel
        .press_delete(false, late + Duration::from_millis(100))
        .expect("the second press deletes");
    assert_eq!(ask.op, PanelOp::ScheduleDelete(2));
    assert!(panel.busy(2));
    panel.on_answer(ask.request, Ok(PanelReply::ScheduleDeleted));
    assert_eq!(panel.tasks().len(), 1);
    assert_eq!(panel.notice(), Some(&Notice::Deleted));
}

#[test]
fn focus_leaving_drops_an_armed_delete() {
    let mut panel = opened(vec![view(1, "A")], true);
    let now = Instant::now();
    panel.press_delete(false, now);
    panel.focus_left();
    assert!(panel.press_delete(false, now).is_none());
}

#[test]
fn toggling_and_running_wait_for_their_answer() {
    let mut panel = opened(vec![view(1, "A")], true);
    let toggle = panel.toggle_enabled().expect("switches off");
    assert!(matches!(
        toggle.op,
        PanelOp::ScheduleSetEnabled(navak_ipc::SetScheduleEnabled {
            id: 1,
            enabled: false
        })
    ));
    assert!(panel.toggle_enabled().is_none(), "one call at a time");
    let mut off = view(1, "A");
    off.task.enabled = false;
    panel.on_answer(toggle.request, Ok(PanelReply::ScheduleTask(Box::new(off))));
    assert!(!panel.tasks()[0].task.enabled);
    let start = panel.run_now().expect("a switched-off task runs by hand");
    assert_eq!(start.op, PanelOp::ScheduleRunNow(1));
    let mut started = run(11, 1, 50, RunStatus::Running);
    started.reason = RunReason::Manual;
    panel.on_answer(
        start.request,
        Ok(PanelReply::ScheduleRunStarted(Box::new(started))),
    );
    assert!(panel.tasks()[0].running);
    assert!(
        panel.run_now().is_none(),
        "a running task does not start twice"
    );
    assert_eq!(panel.notice(), Some(&Notice::Started));
}

#[test]
fn a_busy_task_says_so() {
    let mut panel = opened(vec![view(1, "A")], true);
    let start = panel.run_now().expect("runs");
    panel.on_answer(
        start.request,
        Ok(PanelReply::ScheduleRefused(ScheduleRefusal::Busy)),
    );
    assert_eq!(
        panel.problem(),
        Some(&Problem::Refused(ScheduleRefusal::Busy))
    );
    let ru = Language::Russian.strings();
    let text = words::problem_text(ru, &Problem::Refused(ScheduleRefusal::Busy));
    assert!(text.contains("Идёт прогон"));
}

#[test]
fn the_form_checks_every_field_before_anything_goes() {
    let mut form = TaskForm::new(ZONE, None);
    let problems = form.problems();
    let fields: Vec<_> = problems.iter().map(|(f, _)| *f).collect();
    assert_eq!(
        fields,
        [Field::Name, Field::Prompt, Field::Cron, Field::Cwd]
    );
    assert!(form.draft().is_err());
    form.set(Field::Name, "Inbox");
    form.set(Field::Prompt, "Check the inbox");
    form.set(Field::Cron, "0 9 * *");
    form.set(Field::Cwd, "Projects\\site");
    form.set(Field::Minutes, "abc");
    form.set(Field::Turns, "0");
    let problems = form.problems();
    assert!(problems.contains(&(Field::Cron, FieldProblem::CronFields(4))));
    assert!(problems.contains(&(Field::Cwd, FieldProblem::NotAbsolute)));
    assert!(problems.contains(&(Field::Minutes, FieldProblem::NotNumber)));
    assert!(problems.contains(&(
        Field::Turns,
        FieldProblem::OutOfRange {
            min: 1,
            max: navak_core::schedule::MAX_RUN_TURNS
        }
    )));
    form.set(Field::Cron, "0 25 * * *");
    assert!(matches!(
        form.problems().iter().find(|(f, _)| *f == Field::Cron),
        Some((_, FieldProblem::CronInvalid(_)))
    ));
}

#[test]
fn only_the_schedule_shows_its_problem_before_save_is_pressed() {
    let mut form = TaskForm::new(ZONE, None);
    form.set(Field::Cron, "nonsense");
    assert!(form.shown_problem(Field::Name).is_none());
    assert!(matches!(
        form.shown_problem(Field::Cron),
        Some(FieldProblem::CronFields(1))
    ));
    form.set(Field::Cron, "");
    assert!(
        form.shown_problem(Field::Cron).is_none(),
        "an empty schedule is not an error while typing"
    );
    form.tried = true;
    assert_eq!(form.shown_problem(Field::Name), Some(FieldProblem::Empty));
    assert_eq!(
        form.shown_problem(Field::Cron),
        Some(FieldProblem::NeededToEnable)
    );
}

#[test]
fn a_switched_off_task_saves_without_a_schedule_or_folder() {
    let mut form = TaskForm::new(ZONE, None);
    form.set(Field::Name, "By hand");
    form.set(Field::Prompt, "Summarise the week");
    form.enabled = false;
    let draft = form.draft().expect("a task run by hand");
    assert_eq!(draft.cron, None);
    assert_eq!(draft.cwd, None);
    assert!(!draft.enabled);
    assert_eq!(draft.time_zone, ZONE);
}

#[test]
fn saving_never_widens_the_permission_mode_and_keeps_what_the_card_hides() {
    let mut stored = task(4, "Deploy check");
    stored.permission_mode = Some("bypassPermissions".to_owned());
    stored.description = Some("from Claude Desktop".to_owned());
    stored.catch_up_days = 3;
    stored.max_run_secs = Some(90);
    stored.max_turns = Some(40);
    let form = TaskForm::from_task(&stored);
    assert_eq!(form.dropped_mode.as_deref(), Some("bypassPermissions"));
    assert_eq!(form.minutes, "2");
    let draft = form.draft().expect("a valid task");
    assert_eq!(draft.id, Some(4));
    assert_eq!(draft.permission_mode, None);
    assert_eq!(draft.description.as_deref(), Some("from Claude Desktop"));
    assert_eq!(draft.catch_up_days, Some(3));
    assert_eq!(
        draft.max_run_secs,
        Some(90),
        "unchanged minutes keep the seconds"
    );
    assert_eq!(draft.max_turns, Some(40));
    let mut changed = form;
    changed.set(Field::Minutes, "5");
    assert_eq!(changed.draft().map(|d| d.max_run_secs), Ok(Some(300)));
}

#[test]
fn the_schedule_reads_back_in_words_with_its_next_start() {
    // 2026-12-05 08:00 in Yerevan (UTC+4) is 04:00 UTC: a Saturday.
    let now = jiff::Timestamp::from_second(1_796_443_200)
        .expect("a moment")
        .as_millisecond();
    let ru = super::form::preview("0 9 * * 1-5", ZONE, now, Lang::Ru);
    let CronPreview::Valid { words, next } = ru else {
        panic!("a valid schedule: {ru:?}");
    };
    assert!(words.contains("09:00"), "{words}");
    let next = next.expect("a next start");
    // Monday, 7 December 2026, 09:00 in Yerevan.
    assert_eq!(next, 1_796_619_600_000);
    let en = super::form::preview("0 9 * * 1-5", ZONE, now, Lang::En);
    assert!(matches!(en, CronPreview::Valid { ref words, .. } if words.contains("09:00")));
    assert_eq!(
        super::form::preview("  ", ZONE, now, Lang::Ru),
        CronPreview::Empty
    );
    assert!(matches!(
        super::form::preview("0 9 * * 1-5", "Mars/Olympus", now, Lang::Ru),
        CronPreview::Invalid(FieldProblem::TimeZone(_))
    ));
}

#[test]
fn local_times_name_today_and_tomorrow_and_date_the_rest() {
    let tz = jiff::tz::TimeZone::get(ZONE).expect("a zone");
    let ru = &Language::Russian.strings().schedule;
    let en = &Language::English.strings().schedule;
    // 2026-12-05 08:00 in Yerevan.
    let now = 1_796_443_200_000;
    let hour = 3_600_000;
    assert_eq!(words::local_time(ru, now + hour, now, &tz), "сегодня 09:00");
    assert_eq!(
        words::local_time(en, now + 25 * hour, now, &tz),
        "tomorrow 09:00"
    );
    assert_eq!(
        words::local_time(ru, now - 23 * hour, now, &tz),
        "вчера 09:00"
    );
    assert_eq!(
        words::local_time(ru, now + 72 * hour, now, &tz),
        "08.12 08:00"
    );
    assert_eq!(
        words::local_time(ru, now + 40 * 24 * hour, now, &tz),
        "14.01.2027 08:00"
    );
}

#[test]
fn a_record_of_many_skipped_times_says_how_many_and_from_when() {
    let tz = jiff::tz::TimeZone::get(ZONE).expect("a zone");
    let ru = &Language::Russian.strings().schedule;
    let now = 1_796_443_200_000;
    let mut skipped = run(3, 1, now - 3 * 86_400_000, RunStatus::Skipped);
    skipped.reason = RunReason::OutsideCatchUpWindow;
    skipped.last_slot = Some(now - 86_400_000);
    skipped.slot_count = 3;
    let line = words::run_line(ru, &skipped, now, &tz);
    assert_eq!(
        line,
        "3 моментов, 02.12 08:00 – вчера 08:00 · – Пропущен · старше окна догона"
    );
}

#[test]
fn saving_sends_the_draft_once_and_shows_the_saved_task() {
    let mut panel = opened(vec![view(1, "A")], true);
    panel.begin_new(ZONE, Some("C:\\Projects\\site".to_owned()));
    let asks = panel.form_sources();
    panel.on_answer(asks[0].request, Ok(provider_list()));
    panel.on_answer(asks[1].request, Ok(PanelReply::Agents(Vec::new())));
    assert_eq!(panel.screen(), Screen::Form);
    assert!(panel.save().is_err(), "an empty card sends nothing");
    assert!(panel.form().is_some_and(|f| f.tried));
    panel.set_field(Field::Name, "Report");
    panel.set_field(Field::Prompt, "Write the weekly report");
    panel.set_field(Field::Cron, "0 18 * * 5");
    let ask = panel.save().expect("a valid card goes");
    let PanelOp::ScheduleSave(draft) = &ask.op else {
        panic!("schedule.save");
    };
    assert_eq!(draft.cwd.as_deref(), Some("C:\\Projects\\site"));
    assert_eq!(draft.permission_mode, None);
    assert!(panel.save().is_err(), "no second save while one goes");
    panel.on_answer(
        ask.request,
        Ok(PanelReply::ScheduleTask(Box::new(view(2, "Report")))),
    );
    assert_eq!(panel.screen(), Screen::List);
    assert!(panel.form().is_none());
    assert_eq!(panel.selected().map(|t| t.task.id), Some(2));
    assert_eq!(panel.notice(), Some(&Notice::Saved));
}

fn provider_list() -> PanelReply {
    PanelReply::Providers(serde_json::from_value(serde_json::json!({
        "default": "p-work",
        "providers": [
            {"id":"claude","name":"Claude","kind":"builtin","runtime":"claude","state":{"status":"connected"}},
            {"id":"p-work","name":"Work","kind":"custom","runtime":"claude","state":{"status":"connected"}},
            {"id":"codex","name":"Codex","kind":"builtin","runtime":"codex","state":{"status":"signed_out"}}
        ]
    })).unwrap())
}

#[test]
fn editing_keeps_an_offline_account_and_model_until_a_connected_one_is_chosen() {
    let mut original = view(1, "A");
    original.task.provider = Some(ProviderId::parse("p-removed").unwrap());
    original.task.model = Some("work-model".to_owned());
    let mut panel = opened(vec![original], true);
    panel.begin_edit().unwrap();
    let asks = panel.form_sources();
    panel.on_answer(asks[0].request, Ok(provider_list()));
    panel.on_answer(asks[1].request, Ok(PanelReply::Agents(Vec::new())));
    panel.set_field(Field::Name, "Updated");
    let PanelOp::ScheduleSave(saved) = panel.save().unwrap().op else {
        panic!("expected schedule.save");
    };
    assert_eq!(saved.provider.unwrap().as_str(), "p-removed");
    assert_eq!(saved.model.as_deref(), Some("work-model"));
    panel.begin_edit().unwrap();
    panel.pick_executor(AgentKind::Codex, None);
    assert_eq!(panel.form().unwrap().model, "work-model");
    panel.pick_executor(
        AgentKind::Claude,
        Some(ProviderId::parse("p-work").unwrap()),
    );
    let form = panel.form().unwrap();
    assert_eq!(
        form.provider.as_ref().map(ProviderId::as_str),
        Some("p-work")
    );
    assert!(form.model.is_empty());
}

#[test]
fn a_refused_save_keeps_the_card_to_fix() {
    let mut panel = opened(vec![view(1, "A")], true);
    panel.begin_edit();
    let ask = panel.save().expect("goes");
    panel.on_answer(
        ask.request,
        Ok(PanelReply::ScheduleRefused(ScheduleRefusal::Refused(
            "the task's folder does not exist".to_owned(),
        ))),
    );
    assert_eq!(panel.screen(), Screen::Form);
    assert!(panel.form().is_some_and(|f| !f.saving));
    let en = Language::English.strings();
    let text = words::problem_text(en, panel.problem().expect("a problem"));
    assert_eq!(text, "The engine refused: the task's folder does not exist");
}

fn candidate(folder: &str, manual: bool, already: bool) -> ImportCandidateView {
    ImportCandidateView {
        folder: folder.to_owned(),
        name: folder.to_owned(),
        description: None,
        prompt: "p".to_owned(),
        cron: (!manual).then(|| "0 9 * * *".to_owned()),
        cwd: (!manual).then(|| "C:\\Projects\\site".to_owned()),
        enabled_in_desktop: true,
        notes: if manual {
            vec!["schedule_not_found".to_owned(), "fresh_note".to_owned()]
        } else {
            Vec::new()
        },
        needs_manual_setup: manual,
        already_imported: already,
    }
}

#[test]
fn the_move_from_claude_desktop_picks_complete_tasks_and_names_what_is_missing() {
    let mut panel = opened(Vec::new(), true);
    let asks = panel.open_import();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].op, PanelOp::ScheduleImportPreview);
    let preview = ScheduleImportPreview {
        candidates: vec![
            candidate("daily", false, false),
            candidate("weekly", true, false),
            candidate("old", false, true),
        ],
        skipped: Vec::new(),
        over_limit: 0,
        schedule_source: ImportScheduleSource::Undocumented,
        time_zone: ZONE.to_owned(),
    };
    answer(&mut panel, asks, |_| {
        Some(PanelReply::ScheduleImportPreview(Box::new(preview.clone())))
    });
    let import = panel.import().expect("the preview");
    assert_eq!(import.picked.iter().cloned().collect::<Vec<_>>(), ["daily"]);
    let ru = &Language::Russian.strings().schedule;
    let marks = words::candidate_marks(ru, &preview.candidates[1]);
    assert_eq!(
        marks,
        [
            "нужно донастроить вручную",
            "в Claude Desktop была включена",
            "расписание не найдено",
            "пометка «fresh_note»",
        ]
    );
    // One moved before cannot be picked.
    panel.toggle_import(2);
    assert!(!panel.import().is_some_and(|i| i.is_picked("old")));
    panel.toggle_import(1);
    assert!(panel.import().is_some_and(|i| i.is_picked("weekly")));
    // Both movable ones are picked: «all» clears, again picks both, again clears.
    panel.toggle_import_all();
    assert!(panel.import().is_some_and(|i| i.picked.is_empty()));
    panel.toggle_import_all();
    assert!(panel.import().is_some_and(|i| i.picked.len() == 2));
    panel.toggle_import_all();
    assert!(panel.import().is_some_and(|i| i.picked.is_empty()));
    assert!(
        panel.confirm_import().is_none(),
        "nothing picked moves nothing, not everything"
    );
    panel.toggle_import(0);
    let ask = panel.confirm_import().expect("moves the picked");
    let PanelOp::ScheduleImport(import) = &ask.op else {
        panic!("schedule.import");
    };
    assert_eq!(import.folders, ["daily"]);
    let mut created = view(9, "daily");
    created.task.enabled = false;
    let next = panel.on_answer(
        ask.request,
        Ok(PanelReply::ScheduleImported(Box::new(ScheduleImported {
            created: vec![created],
            already_imported: Vec::new(),
            not_found: Vec::new(),
            refused: vec!["x".to_owned()],
        }))),
    );
    assert!(next.iter().any(|a| a.op == PanelOp::ScheduleImportPreview));
    assert_eq!(panel.tasks().len(), 1);
    assert!(
        !panel.tasks()[0].task.enabled,
        "moved tasks come in switched off"
    );
    let notice = panel.notice().expect("what moved");
    let text = words::notice_text(ru, notice);
    assert!(text.contains("Перенесено: 1, все выключены"), "{text}");
    assert!(text.contains("Не перенесено: 1"), "{text}");
}

#[test]
fn every_string_is_there_in_both_languages() {
    for language in [Language::English, Language::Russian] {
        let s = &language.strings().schedule;
        let all = [
            s.title,
            s.empty_title,
            s.empty_body,
            s.unsupported,
            s.scheduler_off,
            s.imported_off,
            s.import_off,
            s.p_needed,
            s.mode_note,
            s.dropped_mode,
        ];
        assert!(all.iter().all(|text| !text.is_empty()));
        let statuses: std::collections::BTreeSet<_> = s.statuses.iter().collect();
        assert_eq!(statuses.len(), s.statuses.len());
        let marks: std::collections::BTreeSet<_> = s
            .statuses
            .iter()
            .map(|status| status.split(' ').next().unwrap_or_default())
            .collect();
        assert_eq!(
            marks.len(),
            s.statuses.len(),
            "statuses read without colour"
        );
        let reasons: std::collections::BTreeSet<_> = s.reasons.iter().collect();
        assert_eq!(reasons.len(), s.reasons.len());
        for reason in words::REASONS {
            assert_ne!(
                words::reason_text(s, reason),
                s.reasons[words::REASONS.len()]
            );
        }
    }
    let ru = &Language::Russian.strings().schedule;
    assert_eq!(ru.lang, Lang::Ru);
    assert_eq!(Language::English.strings().schedule.lang, Lang::En);
}

#[test]
fn a_task_reads_its_schedule_in_the_windows_language() {
    let ru = &Language::Russian.strings().schedule;
    let en = &Language::English.strings().schedule;
    let v = view(1, "A");
    assert_eq!(words::schedule_text(ru, &v), "каждый будний день в 09:00");
    assert_eq!(words::schedule_text(en, &v), "every weekday at 09:00");
    let mut bare = view(2, "B");
    bare.when = None;
    bare.task.cron = None;
    assert_eq!(words::schedule_text(ru, &bare), ru.no_schedule);
}

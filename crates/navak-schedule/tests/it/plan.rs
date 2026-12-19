//! One tick and simulated days: on time, catch-up after sleep, clock jumps, overlap and
//! clock changes.

#![allow(clippy::unwrap_used, reason = "test helpers")]

use jiff::{SignedDuration, Timestamp};
use navak_schedule::{
    Decision, MISSED_COUNT_CAP, OverlapPolicy, PlanConfig, Planner, Schedule, SchedulerState,
    SkipReason, Skipped, StartKind, Task, TaskId, TaskState, apply, plan,
};

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn task(id: u64, expr: &str, tz: &str, overlap: OverlapPolicy) -> Task {
    Task {
        id: TaskId(id),
        schedule: Schedule::parse(expr, tz).unwrap(),
        overlap,
        enabled: true,
    }
}

fn state_at(id: u64, last_seen: &str) -> SchedulerState {
    let mut s = SchedulerState::new();
    s.insert(TaskId(id), TaskState::new(ts(last_seen)));
    s
}

fn start(id: u64, slot: &str, kind: StartKind) -> Decision {
    Decision::Start {
        task: TaskId(id),
        slot: ts(slot),
        kind,
    }
}

fn skip(id: u64, first: &str, last: &str, count: u32, reason: SkipReason) -> Decision {
    Decision::Skip {
        task: TaskId(id),
        skipped: Skipped {
            first: ts(first),
            last: ts(last),
            count,
            capped: false,
        },
        reason,
    }
}

/// One tick of `plan` with a given state: (name, expression, last_seen, now, expected).
#[test]
fn single_tick_table() {
    use SkipReason::*;
    use StartKind::*;
    let daily = "0 9 * * *";
    let cases: Vec<(&str, &str, &str, &str, Vec<Decision>)> = vec![
        (
            "on time, 30 s after",
            daily,
            "2026-12-07T08:59:30Z",
            "2026-12-07T09:00:30Z",
            vec![start(1, "2026-12-07T09:00:00Z", OnTime)],
        ),
        (
            "exactly at the start time",
            daily,
            "2026-12-07T08:59:30Z",
            "2026-12-07T09:00:00Z",
            vec![start(1, "2026-12-07T09:00:00Z", OnTime)],
        ),
        (
            "nothing due",
            daily,
            "2026-12-07T09:00:30Z",
            "2026-12-07T09:01:30Z",
            vec![],
        ),
        (
            "already handled at last_seen",
            daily,
            "2026-12-07T09:00:00Z",
            "2026-12-07T09:00:30Z",
            vec![],
        ),
        (
            "late within grace is still on time",
            daily,
            "2026-12-07T08:59:00Z",
            "2026-12-07T09:02:00Z",
            vec![start(1, "2026-12-07T09:00:00Z", OnTime)],
        ),
        (
            "late past grace is a catch-up",
            daily,
            "2026-12-07T08:59:00Z",
            "2026-12-07T09:02:01Z",
            vec![start(1, "2026-12-07T09:00:00Z", CatchUp)],
        ),
        (
            "clock jumped forward 5 hours: like sleep",
            daily,
            "2026-12-07T08:00:00Z",
            "2026-12-07T13:00:00Z",
            vec![start(1, "2026-12-07T09:00:00Z", CatchUp)],
        ),
        (
            "clock jumped back an hour: nothing",
            daily,
            "2026-12-07T09:30:00Z",
            "2026-12-07T08:30:00Z",
            vec![],
        ),
        (
            "slept 3 days: one catch-up, two missed",
            daily,
            "2026-12-07T08:00:00Z",
            "2026-12-10T10:00:00Z",
            vec![
                skip(1, "2026-12-07T09:00:00Z", "2026-12-09T09:00:00Z", 3, Missed),
                start(1, "2026-12-10T09:00:00Z", CatchUp),
            ],
        ),
        (
            "slept 3 days, woke on time for today",
            daily,
            "2026-12-07T08:00:00Z",
            "2026-12-10T09:00:20Z",
            vec![
                skip(1, "2026-12-07T09:00:00Z", "2026-12-09T09:00:00Z", 3, Missed),
                start(1, "2026-12-10T09:00:00Z", OnTime),
            ],
        ),
        (
            "slept 10 days: still one catch-up",
            daily,
            "2026-12-01T08:00:00Z",
            "2026-12-11T10:00:00Z",
            vec![
                skip(
                    1,
                    "2026-12-01T09:00:00Z",
                    "2026-12-10T09:00:00Z",
                    10,
                    Missed,
                ),
                start(1, "2026-12-11T09:00:00Z", CatchUp),
            ],
        ),
        (
            "monthly, missed 9 days ago: outside the window",
            "0 9 1 * *",
            "2026-11-25T00:00:00Z",
            "2026-12-10T12:00:00Z",
            vec![skip(
                1,
                "2026-12-01T09:00:00Z",
                "2026-12-01T09:00:00Z",
                1,
                OutsideCatchUpWindow,
            )],
        ),
        (
            "monthly, missed 6 days ago: caught up",
            "0 9 1 * *",
            "2026-11-25T00:00:00Z",
            "2026-12-07T12:00:00Z",
            vec![start(1, "2026-12-01T09:00:00Z", CatchUp)],
        ),
        (
            "weekly, slept 3 weeks: latest in window caught up",
            "0 9 * * 1",
            "2026-11-15T00:00:00Z",
            "2026-12-08T12:00:00Z",
            vec![
                skip(1, "2026-11-16T09:00:00Z", "2026-11-30T09:00:00Z", 3, Missed),
                start(1, "2026-12-07T09:00:00Z", CatchUp),
            ],
        ),
        (
            "every minute, two due in one tick: latest runs",
            "* * * * *",
            "2026-12-07T09:00:30Z",
            "2026-12-07T09:02:05Z",
            vec![
                skip(
                    1,
                    "2026-12-07T09:01:00Z",
                    "2026-12-07T09:01:00Z",
                    1,
                    Superseded,
                ),
                start(1, "2026-12-07T09:02:00Z", OnTime),
            ],
        ),
        (
            "29 February, leap year",
            "0 12 29 2 *",
            "2028-02-29T11:59:30Z",
            "2028-02-29T12:00:30Z",
            vec![start(1, "2028-02-29T12:00:00Z", OnTime)],
        ),
        (
            "29 February, ordinary year: nothing on 1 March",
            "0 12 29 2 *",
            "2027-02-28T00:00:00Z",
            "2027-03-01T12:00:30Z",
            vec![],
        ),
        (
            "last day of February 2026",
            "0 0 L * *",
            "2026-02-27T23:59:30Z",
            "2026-02-28T00:00:30Z",
            vec![start(1, "2026-02-28T00:00:00Z", OnTime)],
        ),
        (
            "last day of month: not on the 30th of a 31-day month",
            "0 0 L * *",
            "2026-12-29T23:59:30Z",
            "2026-12-30T00:00:30Z",
            vec![],
        ),
        (
            "end of month, day 31",
            "0 0 31 * *",
            "2026-12-30T23:59:30Z",
            "2026-12-31T00:00:30Z",
            vec![start(1, "2026-12-31T00:00:00Z", OnTime)],
        ),
    ];
    for (name, expr, last_seen, now, want) in cases {
        let tasks = [task(1, expr, "UTC", OverlapPolicy::Skip)];
        let got = plan(&tasks, &state_at(1, last_seen), ts(now));
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn catch_up_window_is_a_parameter() {
    let planner = Planner {
        config: PlanConfig {
            catch_up_window: SignedDuration::from_hours(10 * 24),
            ..PlanConfig::default()
        },
    };
    let tasks = [task(1, "0 9 1 * *", "UTC", OverlapPolicy::Skip)];
    let got = planner.plan(
        &tasks,
        &state_at(1, "2026-11-25T00:00:00Z"),
        ts("2026-12-10T12:00:00Z"),
    );
    assert_eq!(
        got,
        vec![start(1, "2026-12-01T09:00:00Z", StartKind::CatchUp)]
    );
}

#[test]
fn missed_count_is_capped_for_every_minute_after_ten_days() {
    let tasks = [task(1, "* * * * *", "UTC", OverlapPolicy::Skip)];
    let got = plan(
        &tasks,
        &state_at(1, "2026-12-01T00:00:00Z"),
        ts("2026-12-11T00:00:30Z"),
    );
    assert_eq!(got.len(), 2);
    match got[0] {
        Decision::Skip {
            skipped,
            reason: SkipReason::Missed,
            ..
        } => {
            assert_eq!(skipped.count, MISSED_COUNT_CAP);
            assert!(skipped.capped);
            assert_eq!(skipped.first, ts("2026-12-01T00:01:00Z"));
            assert_eq!(skipped.last, ts("2026-12-10T23:59:00Z"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(got[1], start(1, "2026-12-11T00:00:00Z", StartKind::OnTime));
}

#[test]
fn unknown_task_starts_fresh_and_disabled_task_is_silent() {
    let mut tasks = vec![task(1, "* * * * *", "UTC", OverlapPolicy::Skip)];
    let now = ts("2026-12-07T09:00:30Z");
    // No state yet: nothing is due before the first tick.
    assert!(plan(&tasks, &SchedulerState::new(), now).is_empty());
    let state = apply(&tasks, &SchedulerState::new(), &[], now);
    assert_eq!(state[&TaskId(1)].last_seen, now);

    // Disabled for a day: no decisions, and enabling it does not catch up.
    tasks[0].enabled = false;
    let later = ts("2026-12-08T09:00:30Z");
    assert!(plan(&tasks, &state, later).is_empty());
    let state = apply(&tasks, &state, &[], later);
    tasks[0].enabled = true;
    let next = ts("2026-12-08T09:01:10Z");
    assert_eq!(
        plan(&tasks, &state, next),
        vec![start(1, "2026-12-08T09:01:00Z", StartKind::OnTime)]
    );
}

#[test]
fn plan_is_deterministic_and_keeps_task_order() {
    let tasks = [
        task(3, "0 9 * * *", "UTC", OverlapPolicy::Skip),
        task(1, "0 9 * * *", "Asia/Yerevan", OverlapPolicy::Skip),
        task(2, "0 9 * * *", "UTC", OverlapPolicy::QueueOne),
    ];
    let mut state = SchedulerState::new();
    for id in [1, 2, 3] {
        state.insert(TaskId(id), TaskState::new(ts("2026-12-07T00:00:00Z")));
    }
    let now = ts("2026-12-07T09:00:30Z");
    let a = plan(&tasks, &state, now);
    let b = plan(&tasks, &state, now);
    assert_eq!(a, b);
    assert_eq!(
        a,
        vec![
            start(3, "2026-12-07T09:00:00Z", StartKind::OnTime),
            start(1, "2026-12-07T05:00:00Z", StartKind::CatchUp),
            start(2, "2026-12-07T09:00:00Z", StartKind::OnTime),
        ]
    );
}

#[test]
fn overlap_skip_while_running() {
    let tasks = [task(1, "* * * * *", "UTC", OverlapPolicy::Skip)];
    let mut state = state_at(1, "2026-12-07T09:00:30Z");
    state.get_mut(&TaskId(1)).unwrap().running = true;
    assert_eq!(
        plan(&tasks, &state, ts("2026-12-07T09:01:10Z")),
        vec![skip(
            1,
            "2026-12-07T09:01:00Z",
            "2026-12-07T09:01:00Z",
            1,
            SkipReason::PreviousRunActive
        )]
    );
}

#[test]
fn overlap_queue_one() {
    let tasks = [task(1, "* * * * *", "UTC", OverlapPolicy::QueueOne)];
    let mut state = state_at(1, "2026-12-07T09:00:30Z");
    state.get_mut(&TaskId(1)).unwrap().running = true;

    // First overlap: queued.
    let now = ts("2026-12-07T09:01:10Z");
    let d = plan(&tasks, &state, now);
    assert_eq!(
        d,
        vec![Decision::Queue {
            task: TaskId(1),
            slot: ts("2026-12-07T09:01:00Z")
        }]
    );
    let state = apply(&tasks, &state, &d, now);

    // Second overlap: one is already waiting.
    let now = ts("2026-12-07T09:02:10Z");
    let d = plan(&tasks, &state, now);
    assert_eq!(
        d,
        vec![skip(
            1,
            "2026-12-07T09:02:00Z",
            "2026-12-07T09:02:00Z",
            1,
            SkipReason::AlreadyQueued
        )]
    );
    let mut state = apply(&tasks, &state, &d, now);

    // The run ends; the next tick has no new start time and starts the waiting one.
    state.get_mut(&TaskId(1)).unwrap().finish_run();
    let now = ts("2026-12-07T09:02:40Z");
    let d = plan(&tasks, &state, now);
    assert_eq!(
        d,
        vec![start(1, "2026-12-07T09:01:00Z", StartKind::FromQueue)]
    );
    let state = apply(&tasks, &state, &d, now);
    assert!(state[&TaskId(1)].running);
    assert_eq!(state[&TaskId(1)].queued, None);
}

#[test]
fn queued_start_time_is_overtaken_by_a_new_one() {
    let tasks = [task(1, "* * * * *", "UTC", OverlapPolicy::QueueOne)];
    let mut state = state_at(1, "2026-12-07T09:01:30Z");
    state.get_mut(&TaskId(1)).unwrap().queued = Some(ts("2026-12-07T09:01:00Z"));
    assert_eq!(
        plan(&tasks, &state, ts("2026-12-07T09:02:10Z")),
        vec![
            skip(
                1,
                "2026-12-07T09:01:00Z",
                "2026-12-07T09:01:00Z",
                1,
                SkipReason::Superseded
            ),
            start(1, "2026-12-07T09:02:00Z", StartKind::OnTime),
        ]
    );
}

/// Ticks every `step` from `from` to `to`; a run ends `run_for` after it starts.
/// Returns every decision with the tick time.
fn simulate(
    tasks: &[Task],
    mut state: SchedulerState,
    from: Timestamp,
    to: Timestamp,
    step: SignedDuration,
    run_for: SignedDuration,
) -> Vec<(Timestamp, Decision)> {
    let mut log = Vec::new();
    let mut ends: Vec<(TaskId, Timestamp)> = Vec::new();
    let mut now = from;
    while now <= to {
        ends.retain(|(id, end)| {
            if *end <= now {
                state.get_mut(id).unwrap().finish_run();
                false
            } else {
                true
            }
        });
        let d = plan(tasks, &state, now);
        for decision in &d {
            if let Decision::Start { task, .. } = decision {
                ends.push((*task, now + run_for));
            }
            log.push((now, *decision));
        }
        state = apply(tasks, &state, &d, now);
        now += step;
    }
    log
}

fn starts(log: &[(Timestamp, Decision)]) -> Vec<Timestamp> {
    log.iter()
        .filter_map(|(_, d)| match d {
            Decision::Start { slot, .. } => Some(*slot),
            _ => None,
        })
        .collect()
}

#[test]
fn every_minute_with_a_long_run_skips_until_it_ends() {
    let tasks = [task(1, "* * * * *", "UTC", OverlapPolicy::Skip)];
    let from = ts("2026-12-07T08:59:50Z");
    let log = simulate(
        &tasks,
        state_at(1, "2026-12-07T08:59:00Z"),
        from,
        ts("2026-12-07T10:00:00Z"),
        SignedDuration::from_secs(30),
        SignedDuration::from_mins(25),
    );
    let s = starts(&log);
    // Runs start at 09:00, then the first minute after each 25-minute run.
    assert_eq!(
        s,
        vec![
            ts("2026-12-07T09:00:00Z"),
            ts("2026-12-07T09:25:00Z"),
            ts("2026-12-07T09:50:00Z"),
        ]
    );
    let active = log
        .iter()
        .filter(|(_, d)| {
            matches!(
                d,
                Decision::Skip {
                    reason: SkipReason::PreviousRunActive,
                    ..
                }
            )
        })
        .count();
    // The last tick is 09:59:50, so 60 start times (09:00..09:59) were seen: 3 started,
    // the rest skipped while a run was active.
    assert_eq!(active, 60 - 3);
}

#[test]
fn every_minute_with_a_long_run_queue_one_keeps_one_waiting() {
    let tasks = [task(1, "* * * * *", "UTC", OverlapPolicy::QueueOne)];
    let log = simulate(
        &tasks,
        state_at(1, "2026-12-07T08:59:00Z"),
        ts("2026-12-07T08:59:50Z"),
        ts("2026-12-07T09:30:00Z"),
        SignedDuration::from_secs(30),
        // Ends between two minutes, so a tick with no new start time picks up the queue.
        SignedDuration::from_secs(10 * 60 + 15),
    );
    let kinds: Vec<StartKind> = log
        .iter()
        .filter_map(|(_, d)| match d {
            Decision::Start { kind, .. } => Some(*kind),
            _ => None,
        })
        .collect();
    assert!(kinds.contains(&StartKind::FromQueue), "{kinds:?}");
    // Never two runs at once: every start comes after the previous run's end.
    let s: Vec<Timestamp> = log
        .iter()
        .filter(|(_, d)| matches!(d, Decision::Start { .. }))
        .map(|(t, _)| *t)
        .collect();
    for pair in s.windows(2) {
        assert!(pair[1].duration_since(pair[0]) >= SignedDuration::from_secs(10 * 60 + 15));
    }
}

#[test]
fn clock_set_back_an_hour_does_not_repeat_a_run() {
    let tasks = [task(1, "0 9 * * *", "UTC", OverlapPolicy::Skip)];
    let state = state_at(1, "2026-12-07T08:59:30Z");
    let now = ts("2026-12-07T09:00:30Z");
    let d = plan(&tasks, &state, now);
    assert_eq!(d.len(), 1);
    let mut state = apply(&tasks, &state, &d, now);
    state.get_mut(&TaskId(1)).unwrap().finish_run();

    // The clock goes back to 08:05 and then runs normally for two hours.
    let log = simulate(
        &tasks,
        state,
        ts("2026-12-07T08:05:00Z"),
        ts("2026-12-07T10:05:00Z"),
        SignedDuration::from_mins(1),
        SignedDuration::from_mins(1),
    );
    assert!(log.is_empty(), "{log:?}");
}

#[test]
fn clock_set_back_keeps_the_cursor() {
    let tasks = [task(1, "0 9 * * *", "UTC", OverlapPolicy::Skip)];
    let state = state_at(1, "2026-12-07T09:30:00Z");
    let back = ts("2026-12-07T08:30:00Z");
    let state = apply(&tasks, &state, &[], back);
    assert_eq!(state[&TaskId(1)].last_seen, ts("2026-12-07T09:30:00Z"));
}

#[test]
fn sleep_three_days_then_ticks_normally() {
    let tasks = [task(1, "0 9 * * *", "Asia/Yerevan", OverlapPolicy::Skip)];
    // Last tick Monday 12:00 Yerevan; the computer wakes Thursday 15:00 Yerevan.
    let state = state_at(1, "2026-12-07T08:00:00Z");
    let wake = ts("2026-12-10T11:00:00Z");
    let d = plan(&tasks, &state, wake);
    assert_eq!(
        d,
        vec![
            skip(
                1,
                "2026-12-08T05:00:00Z",
                "2026-12-09T05:00:00Z",
                2,
                SkipReason::Missed
            ),
            start(1, "2026-12-10T05:00:00Z", StartKind::CatchUp),
        ]
    );
    let mut state = apply(&tasks, &state, &d, wake);
    state.get_mut(&TaskId(1)).unwrap().finish_run();
    // Next morning: on time, once.
    let log = simulate(
        &tasks,
        state,
        ts("2026-12-10T11:01:00Z"),
        ts("2026-12-11T12:00:00Z"),
        SignedDuration::from_mins(1),
        SignedDuration::from_mins(5),
    );
    assert_eq!(starts(&log), vec![ts("2026-12-11T05:00:00Z")]);
}

/// A minute-by-minute tick across each clock change gives one start per local day.
#[test]
fn simulated_ticks_across_clock_changes() {
    let cases: &[(&str, &str, &str, &str, &[&str])] = &[
        (
            "30 1 * * *",
            "Europe/London",
            "2026-03-28T12:00:00Z",
            "2026-03-30T12:00:00Z",
            &["2026-03-29T01:00:00Z", "2026-03-30T00:30:00Z"],
        ),
        (
            "30 1 * * *",
            "Europe/London",
            "2026-10-24T12:00:00Z",
            "2026-10-26T12:00:00Z",
            &["2026-10-25T00:30:00Z", "2026-10-26T01:30:00Z"],
        ),
        (
            "30 2 * * *",
            "America/New_York",
            "2026-03-07T12:00:00Z",
            "2026-03-09T12:00:00Z",
            &["2026-03-08T07:00:00Z", "2026-03-09T06:30:00Z"],
        ),
        (
            "30 1 * * *",
            "America/New_York",
            "2026-10-31T12:00:00Z",
            "2026-11-02T12:00:00Z",
            &["2026-11-01T05:30:00Z", "2026-11-02T06:30:00Z"],
        ),
        (
            "30 1 * * *",
            "Asia/Yerevan",
            "2026-03-28T12:00:00Z",
            "2026-03-30T12:00:00Z",
            &["2026-03-28T21:30:00Z", "2026-03-29T21:30:00Z"],
        ),
    ];
    for (expr, tz, from, to, want) in cases {
        let tasks = [task(1, expr, tz, OverlapPolicy::Skip)];
        let log = simulate(
            &tasks,
            state_at(1, from),
            ts(from),
            ts(to),
            SignedDuration::from_mins(1),
            SignedDuration::from_mins(5),
        );
        let want: Vec<Timestamp> = want.iter().map(|s| ts(s)).collect();
        assert_eq!(starts(&log), want, "{expr} in {tz}");
        assert!(
            log.iter().all(|(_, d)| matches!(
                d,
                Decision::Start {
                    kind: StartKind::OnTime,
                    ..
                }
            )),
            "{expr} in {tz}: {log:?}"
        );
    }
}

/// Property over many sleep lengths and schedules: at most one start per tick per task,
/// never a start time at or before the cursor, and every due start time accounted for
/// exactly once (started, queued or skipped) when the count is not capped.
#[test]
fn every_due_start_time_is_accounted_for_once() {
    let exprs = [
        "0 9 * * *",
        "*/7 * * * *",
        "0 9 * * 1-5",
        "0 0 L * *",
        "30 1 * * *",
        "0 */3 * * *",
    ];
    let zones = ["UTC", "Asia/Yerevan", "Europe/London", "America/New_York"];
    let sleeps_h = [0i64, 1, 5, 25, 72, 24 * 8, 24 * 10];
    let base = ts("2026-03-26T10:17:00Z");
    for expr in exprs {
        for tz in zones {
            for (i, sleep) in sleeps_h.iter().enumerate() {
                let tasks = [task(1, expr, tz, OverlapPolicy::Skip)];
                let last_seen = base + SignedDuration::from_hours(i as i64 * 37);
                let now =
                    last_seen + SignedDuration::from_hours(*sleep) + SignedDuration::from_secs(20);
                let state = state_at(1, &last_seen.to_string());
                let d = plan(&tasks, &state, now);
                let started = d
                    .iter()
                    .filter(|x| matches!(x, Decision::Start { .. }))
                    .count();
                assert!(started <= 1, "{expr} {tz} {sleep}h: {d:?}");
                let due = tasks[0].schedule.due_between(last_seen, now).count() as u32;
                let mut accounted = 0u32;
                let mut capped = false;
                for x in &d {
                    match x {
                        Decision::Start { slot, .. } | Decision::Queue { slot, .. } => {
                            assert!(*slot > last_seen && *slot <= now);
                            accounted += 1;
                        }
                        Decision::Skip { skipped, .. } => {
                            assert!(skipped.first > last_seen && skipped.last <= now);
                            capped |= skipped.capped;
                            accounted += skipped.count;
                        }
                    }
                }
                if capped {
                    assert!(due > accounted, "{expr} {tz} {sleep}h: {d:?}");
                } else {
                    assert_eq!(accounted, due, "{expr} {tz} {sleep}h: {d:?}");
                }
                // A second tick at the same time after applying does nothing new.
                let next = apply(&tasks, &state, &d, now);
                let again = plan(&tasks, &next, now);
                assert!(again.is_empty(), "{expr} {tz} {sleep}h: {again:?}");
            }
        }
    }
}

//! Parsing, `next_after` and `due_between`, including clock changes.

#![allow(clippy::unwrap_used, reason = "test helpers")]

use jiff::Timestamp;
use navak_schedule::{Schedule, ScheduleError};

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn sched(expr: &str, tz: &str) -> Schedule {
    Schedule::parse(expr, tz).unwrap()
}

#[test]
fn parse_errors_are_specific() {
    let cases: &[(&str, &str, &str)] = &[
        ("0 9 * *", "UTC", "fields"),
        ("0 0 9 * * *", "UTC", "fields"),
        ("", "UTC", "fields"),
        ("61 * * * *", "UTC", "not valid"),
        ("0 25 * * *", "UTC", "not valid"),
        ("0 9 * 13 *", "UTC", "not valid"),
        ("0 9 * * MOX", "UTC", "not valid"),
        ("0 9 * * *", "Caucasus Standard Time", "unknown time zone"),
        ("0 9 * * *", "Europe/Londn", "unknown time zone"),
    ];
    for (expr, tz, want) in cases {
        let err = Schedule::parse(expr, tz).unwrap_err().to_string();
        assert!(err.contains(want), "{expr:?} in {tz}: {err}");
    }
}

#[test]
fn field_count_error_reports_the_count() {
    match Schedule::parse("* * * *", "UTC") {
        Err(ScheduleError::FieldCount { found, .. }) => assert_eq!(found, 4),
        other => panic!("{other:?}"),
    }
}

#[test]
fn empty_window_is_rejected() {
    let err = sched("0 9 * * *", "UTC")
        .with_window(
            Some(ts("2026-12-10T00:00:00Z")),
            Some(ts("2026-12-01T00:00:00Z")),
        )
        .unwrap_err();
    assert!(matches!(err, ScheduleError::EmptyWindow { .. }));
}

#[test]
fn accessors_keep_what_was_given() {
    let s = sched("  0 9 * * 1-5 ", "Asia/Yerevan");
    assert_eq!(s.expression(), "0 9 * * 1-5");
    assert_eq!(s.time_zone(), "Asia/Yerevan");
    assert_eq!(s.not_before(), None);
    assert_eq!(s.not_after(), None);
}

/// (expression, zone, after, expected next start).
const NEXT: &[(&str, &str, &str, &str)] = &[
    // Yerevan: UTC+4 all year, no clock changes.
    (
        "0 9 * * *",
        "Asia/Yerevan",
        "2026-12-05T00:00:00Z",
        "2026-12-05T05:00:00Z",
    ),
    (
        "0 9 * * *",
        "Asia/Yerevan",
        "2026-07-05T05:00:00Z",
        "2026-07-06T05:00:00Z",
    ),
    (
        "30 1 * * *",
        "Asia/Yerevan",
        "2026-03-28T22:00:00Z",
        "2026-03-29T21:30:00Z",
    ),
    // Weekdays: Saturday 5 December 2026 -> Monday 7 December.
    (
        "0 9 * * 1-5",
        "Asia/Yerevan",
        "2026-12-05T06:00:00Z",
        "2026-12-07T05:00:00Z",
    ),
    (
        "0 9 * * MON-FRI",
        "UTC",
        "2026-12-04T09:00:00Z",
        "2026-12-07T09:00:00Z",
    ),
    // Strictly after: a start time equal to `t` is not returned.
    (
        "0 9 * * *",
        "UTC",
        "2026-12-05T09:00:00Z",
        "2026-12-06T09:00:00Z",
    ),
    // Sub-second `t` just after a start time.
    (
        "0 9 * * *",
        "UTC",
        "2026-12-05T09:00:00.5Z",
        "2026-12-06T09:00:00Z",
    ),
    (
        "* * * * *",
        "UTC",
        "2026-12-05T09:00:00Z",
        "2026-12-05T09:01:00Z",
    ),
    (
        "*/15 * * * *",
        "UTC",
        "2026-12-05T09:07:00Z",
        "2026-12-05T09:15:00Z",
    ),
    // London spring forward, 29 March 2026: 01:00 GMT -> 02:00 BST. 01:30 does not exist
    // and runs once at the end of the gap, 02:00 BST (01:00Z).
    (
        "30 1 * * *",
        "Europe/London",
        "2026-03-28T12:00:00Z",
        "2026-03-29T01:00:00Z",
    ),
    (
        "30 1 * * *",
        "Europe/London",
        "2026-03-29T01:00:00Z",
        "2026-03-30T00:30:00Z",
    ),
    // London fall back, 25 October 2026: 02:00 BST -> 01:00 GMT. 01:30 happens twice and
    // runs once, on the first pass (01:30 BST, 00:30Z).
    (
        "30 1 * * *",
        "Europe/London",
        "2026-10-24T12:00:00Z",
        "2026-10-25T00:30:00Z",
    ),
    (
        "30 1 * * *",
        "Europe/London",
        "2026-10-25T00:30:00Z",
        "2026-10-26T01:30:00Z",
    ),
    // New York spring forward, 8 March 2026: 02:00 EST -> 03:00 EDT (07:00Z).
    (
        "30 2 * * *",
        "America/New_York",
        "2026-03-07T12:00:00Z",
        "2026-03-08T07:00:00Z",
    ),
    (
        "30 2 * * *",
        "America/New_York",
        "2026-03-08T07:00:00Z",
        "2026-03-09T06:30:00Z",
    ),
    // New York fall back, 1 November 2026: 02:00 EDT -> 01:00 EST (06:00Z).
    (
        "30 1 * * *",
        "America/New_York",
        "2026-10-31T12:00:00Z",
        "2026-11-01T05:30:00Z",
    ),
    (
        "30 1 * * *",
        "America/New_York",
        "2026-11-01T05:30:00Z",
        "2026-11-02T06:30:00Z",
    ),
    // A list of hours counts as fixed times: once on the first pass of the repeated hour.
    (
        "30 1,13 * * *",
        "America/New_York",
        "2026-11-01T05:30:00Z",
        "2026-11-01T18:30:00Z",
    ),
    // Intervals follow real time: in the London gap 01:00 and 01:30 do not exist.
    (
        "*/30 * * * *",
        "Europe/London",
        "2026-03-29T00:30:00Z",
        "2026-03-29T01:00:00Z",
    ),
    // ... and both passes of the repeated hour are real half hours.
    (
        "*/30 * * * *",
        "Europe/London",
        "2026-10-25T00:30:00Z",
        "2026-10-25T01:00:00Z",
    ),
    // 29 February: the next one after 2026 is in 2028.
    (
        "0 12 29 2 *",
        "UTC",
        "2026-01-01T00:00:00Z",
        "2028-02-29T12:00:00Z",
    ),
    // Last day of the month.
    (
        "0 0 L * *",
        "UTC",
        "2026-02-10T00:00:00Z",
        "2026-02-28T00:00:00Z",
    ),
    (
        "0 0 L * *",
        "UTC",
        "2028-02-10T00:00:00Z",
        "2028-02-29T00:00:00Z",
    ),
    (
        "0 0 L * *",
        "UTC",
        "2026-04-30T00:00:00Z",
        "2026-05-31T00:00:00Z",
    ),
    // Day 31 skips months without one.
    (
        "0 0 31 * *",
        "UTC",
        "2026-04-01T00:00:00Z",
        "2026-05-31T00:00:00Z",
    ),
    // Day of month and day of week together: either one is enough (Vixie cron, Claude).
    (
        "0 9 13 * 1",
        "UTC",
        "2026-11-09T09:00:00Z",
        "2026-11-13T09:00:00Z",
    ),
    (
        "0 9 13 * 1",
        "UTC",
        "2026-11-13T09:00:00Z",
        "2026-11-16T09:00:00Z",
    ),
    // Last Friday of the month and the second Monday.
    (
        "0 18 * * 5L",
        "UTC",
        "2026-12-01T00:00:00Z",
        "2026-12-25T18:00:00Z",
    ),
    (
        "0 10 * * 1#2",
        "UTC",
        "2026-12-01T00:00:00Z",
        "2026-12-14T10:00:00Z",
    ),
];

#[test]
fn next_after_table() {
    for (expr, tz, after, want) in NEXT {
        let got = sched(expr, tz).next_after(ts(after));
        assert_eq!(got, Some(ts(want)), "{expr} in {tz} after {after}");
    }
}

#[test]
fn window_bounds_start_times() {
    let s = sched("0 9 * * *", "UTC")
        .with_window(
            Some(ts("2026-12-10T09:00:00Z")),
            Some(ts("2026-12-12T09:00:00Z")),
        )
        .unwrap();
    // Before the window: the first start is the bound itself.
    assert_eq!(
        s.next_after(ts("2026-12-01T00:00:00Z")),
        Some(ts("2026-12-10T09:00:00Z"))
    );
    assert_eq!(
        s.next_after(ts("2026-12-11T09:00:00Z")),
        Some(ts("2026-12-12T09:00:00Z"))
    );
    // After the end: nothing more.
    assert_eq!(s.next_after(ts("2026-12-12T09:00:00Z")), None);
    assert_eq!(
        s.latest_at_or_before(ts("2026-12-20T00:00:00Z")),
        Some(ts("2026-12-12T09:00:00Z"))
    );
    assert_eq!(s.latest_at_or_before(ts("2026-12-09T23:00:00Z")), None);
    let all = s
        .due_between(ts("2026-11-01T00:00:00Z"), ts("2027-01-01T00:00:00Z"))
        .count();
    assert_eq!(all, 3);
}

#[test]
fn sub_second_not_before_is_respected() {
    let s = sched("* * * * *", "UTC")
        .with_window(Some(ts("2026-12-10T09:00:00.25Z")), None)
        .unwrap();
    assert_eq!(
        s.next_after(ts("2026-12-01T00:00:00Z")),
        Some(ts("2026-12-10T09:01:00Z"))
    );
}

#[test]
fn due_between_is_half_open_and_ordered() {
    let s = sched("0 * * * *", "UTC");
    let got: Vec<_> = s
        .due_between(ts("2026-12-05T09:00:00Z"), ts("2026-12-05T12:00:00Z"))
        .collect();
    assert_eq!(
        got,
        vec![
            ts("2026-12-05T10:00:00Z"),
            ts("2026-12-05T11:00:00Z"),
            ts("2026-12-05T12:00:00Z"),
        ]
    );
}

#[test]
fn due_between_is_empty_when_the_clock_went_back() {
    let s = sched("* * * * *", "UTC");
    assert_eq!(
        s.due_between(ts("2026-12-05T10:00:00Z"), ts("2026-12-05T09:00:00Z"))
            .count(),
        0
    );
    assert_eq!(
        s.due_between(ts("2026-12-05T10:00:00Z"), ts("2026-12-05T10:00:00Z"))
            .count(),
        0
    );
}

/// Daily fixed-time schedules give exactly one start per local day across both clock
/// changes, in zones with and without them.
#[test]
fn one_start_per_day_across_clock_changes() {
    let cases: &[(&str, &str, &str, &str, usize)] = &[
        // Spring forward week and fall back week in London and New York.
        (
            "30 1 * * *",
            "Europe/London",
            "2026-03-26T12:00:00Z",
            "2026-04-01T12:00:00Z",
            6,
        ),
        (
            "30 1 * * *",
            "Europe/London",
            "2026-10-22T12:00:00Z",
            "2026-10-28T12:00:00Z",
            6,
        ),
        (
            "0 1 * * *",
            "Europe/London",
            "2026-10-22T12:00:00Z",
            "2026-10-28T12:00:00Z",
            6,
        ),
        (
            "30 2 * * *",
            "America/New_York",
            "2026-03-05T12:00:00Z",
            "2026-03-11T12:00:00Z",
            6,
        ),
        (
            "30 1 * * *",
            "America/New_York",
            "2026-10-29T12:00:00Z",
            "2026-11-04T12:00:00Z",
            6,
        ),
        (
            "30 1 * * *",
            "Asia/Yerevan",
            "2026-03-26T12:00:00Z",
            "2026-04-01T12:00:00Z",
            6,
        ),
        // A whole year, no clock change in Yerevan.
        (
            "0 9 * * *",
            "Asia/Yerevan",
            "2026-01-01T00:00:00Z",
            "2027-01-01T00:00:00Z",
            365,
        ),
    ];
    for (expr, tz, from, to, want) in cases {
        let s = sched(expr, tz);
        let got: Vec<_> = s.due_between(ts(from), ts(to)).collect();
        assert_eq!(got.len(), *want, "{expr} in {tz}: {got:?}");
        // No two starts on the same local day.
        let tzone = jiff::tz::TimeZone::get(tz).unwrap();
        let mut days: Vec<_> = got
            .iter()
            .map(|t| t.to_zoned_datetime(tzone.clone()).date())
            .collect();
        days.dedup();
        assert_eq!(days.len(), *want, "{expr} in {tz}");
    }
}

#[test]
fn latest_at_or_before_agrees_with_forward_search_across_fall_back() {
    // During the second pass of the repeated hour, the latest start is still the first
    // pass, not a second 01:30.
    let s = sched("30 1 * * *", "Europe/London");
    assert_eq!(
        s.latest_at_or_before(ts("2026-10-25T01:45:00Z")),
        Some(ts("2026-10-25T00:30:00Z"))
    );
    let s = sched("30 1 * * *", "America/New_York");
    assert_eq!(
        s.latest_at_or_before(ts("2026-11-01T06:45:00Z")),
        Some(ts("2026-11-01T05:30:00Z"))
    );
    // Spring gap: the moved start counts.
    let s = sched("30 1 * * *", "Europe/London");
    assert_eq!(
        s.latest_at_or_before(ts("2026-03-29T01:10:00Z")),
        Some(ts("2026-03-29T01:00:00Z"))
    );
}

#[test]
fn every_29_february_in_a_decade() {
    let s = sched("0 12 29 2 *", "Asia/Yerevan");
    let got: Vec<_> = s
        .due_between(ts("2026-01-01T00:00:00Z"), ts("2036-01-01T00:00:00Z"))
        .collect();
    assert_eq!(
        got,
        vec![ts("2028-02-29T08:00:00Z"), ts("2032-02-29T08:00:00Z"),]
    );
}

#[test]
fn last_day_of_month_through_a_year() {
    let s = sched("0 0 L * *", "UTC");
    let days: Vec<i8> = s
        .due_between(ts("2027-12-31T12:00:00Z"), ts("2028-12-31T12:00:00Z"))
        .map(|t| t.to_zoned_datetime(jiff::tz::TimeZone::UTC).day())
        .collect();
    assert_eq!(days, vec![31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]);
}

//! Descriptions for people and run budgets.

#![allow(clippy::unwrap_used, reason = "test helpers")]

use jiff::SignedDuration;
use navak_schedule::{BudgetExceeded, BudgetVerdict, Lang, RunBudget, RunCounters, Schedule};

#[test]
fn descriptions_table() {
    let cases: &[(&str, &str, &str)] = &[
        ("* * * * *", "каждую минуту", "every minute"),
        ("*/5 * * * *", "каждые 5 минут", "every 5 minutes"),
        ("*/2 * * * *", "каждые 2 минуты", "every 2 minutes"),
        ("*/21 * * * *", "каждые 21 минуту", "every 21 minutes"),
        ("15 * * * *", "каждый час в :15", "every hour at :15"),
        ("0 */3 * * *", "каждые 3 часа", "every 3 hours"),
        ("0 */12 * * *", "каждые 12 часов", "every 12 hours"),
        ("0 9 * * *", "каждый день в 09:00", "every day at 09:00"),
        (
            "0 9 * * 1-5",
            "каждый будний день в 09:00",
            "every weekday at 09:00",
        ),
        (
            "30 8 * * MON-FRI",
            "каждый будний день в 08:30",
            "every weekday at 08:30",
        ),
        (
            "0 10 * * 0,6",
            "по выходным в 10:00",
            "every Saturday and Sunday at 10:00",
        ),
        (
            "0 9 * * 1",
            "каждый понедельник в 09:00",
            "every Monday at 09:00",
        ),
        (
            "0 9 * * 3",
            "каждую среду в 09:00",
            "every Wednesday at 09:00",
        ),
        (
            "0 9 * * 7",
            "каждое воскресенье в 09:00",
            "every Sunday at 09:00",
        ),
        (
            "0 9 * * 1,3,5",
            "по понедельникам, средам и пятницам в 09:00",
            "every Monday, Wednesday and Friday at 09:00",
        ),
        (
            "0 9,18 * * *",
            "каждый день в 09:00 и 18:00",
            "every day at 09:00 and 18:00",
        ),
        (
            "0 3 1 * *",
            "каждый месяц 1-го числа в 03:00",
            "on day 1 of every month at 03:00",
        ),
        (
            "0 0 L * *",
            "в последний день каждого месяца в 00:00",
            "on the last day of every month at 00:00",
        ),
        (
            "0 12 29 2 *",
            "каждый год 29 февраля в 12:00",
            "every year on February 29 at 12:00",
        ),
    ];
    for (expr, ru, en) in cases {
        let s = Schedule::parse(expr, "UTC").unwrap();
        assert_eq!(s.describe(Lang::Ru), *ru, "{expr}");
        assert_eq!(s.describe(Lang::En), *en, "{expr}");
    }
}

#[test]
fn uncommon_shapes_fall_back() {
    for expr in ["0 9 13 * 5", "0 18 * * 5L", "5-10 9 * * *", "0 9 * 1-3 *"] {
        let s = Schedule::parse(expr, "UTC").unwrap();
        assert_eq!(s.describe(Lang::Ru), format!("по расписанию cron «{expr}»"));
        let en = s.describe(Lang::En);
        assert!(!en.is_empty() && !en.contains('«'), "{expr}: {en}");
    }
}

#[test]
fn budget_table() {
    let budget = RunBudget {
        max_duration: Some(SignedDuration::from_mins(30)),
        max_turns: Some(40),
        max_limit_share: Some(5.0),
    };
    let c = |mins: i64, turns: u32, share: Option<f64>| RunCounters {
        elapsed: SignedDuration::from_mins(mins),
        turns,
        limit_share_used: share,
    };
    let cases: Vec<(RunCounters, BudgetVerdict)> = vec![
        (c(0, 0, None), BudgetVerdict::Continue),
        (c(29, 39, Some(4.9)), BudgetVerdict::Continue),
        (
            c(30, 0, None),
            BudgetVerdict::Stop(BudgetExceeded::Duration {
                limit: SignedDuration::from_mins(30),
                elapsed: SignedDuration::from_mins(30),
            }),
        ),
        (
            c(1, 40, None),
            BudgetVerdict::Stop(BudgetExceeded::Turns {
                limit: 40,
                used: 40,
            }),
        ),
        (
            c(1, 1, Some(5.5)),
            BudgetVerdict::Stop(BudgetExceeded::LimitShare {
                limit: 5.0,
                used: 5.5,
            }),
        ),
        // Unknown share never stops a run.
        (c(1, 1, None), BudgetVerdict::Continue),
        // Several reached: time first.
        (
            c(31, 50, Some(9.0)),
            BudgetVerdict::Stop(BudgetExceeded::Duration {
                limit: SignedDuration::from_mins(30),
                elapsed: SignedDuration::from_mins(31),
            }),
        ),
    ];
    for (counters, want) in cases {
        assert_eq!(budget.check(&counters), want, "{counters:?}");
    }
}

#[test]
fn no_budget_never_stops() {
    let counters = RunCounters {
        elapsed: SignedDuration::from_hours(1000),
        turns: u32::MAX,
        limit_share_used: Some(100.0),
    };
    assert_eq!(
        RunBudget::default().check(&counters),
        BudgetVerdict::Continue
    );
}

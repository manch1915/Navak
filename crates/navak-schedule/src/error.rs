//! Errors raised while building a schedule.

use jiff::Timestamp;

/// Why a schedule could not be built.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ScheduleError {
    /// The expression does not have the five fields minute, hour, day of month, month and
    /// day of week.
    #[error(
        "cron expression `{expr}` has {found} fields; expected 5: minute hour day-of-month month day-of-week"
    )]
    FieldCount {
        /// The expression as given.
        expr: String,
        /// How many whitespace-separated fields it has.
        found: usize,
    },
    /// The expression has five fields but one of them is not valid cron.
    #[error("cron expression `{expr}` is not valid: {source}")]
    Expression {
        /// The expression as given.
        expr: String,
        /// What the cron parser objected to.
        #[source]
        source: croner::CronError,
    },
    /// The time zone name is not in the IANA database, for example a typo or a Windows
    /// zone name such as `Caucasus Standard Time`.
    #[error("unknown time zone `{name}`; expected an IANA name such as `Asia/Yerevan`")]
    UnknownTimeZone {
        /// The name as given.
        name: String,
    },
    /// The "not before" bound lies after the "not after" bound, so the schedule would never
    /// fire.
    #[error("schedule window is empty: not before {not_before} is after not after {not_after}")]
    EmptyWindow {
        /// The earliest allowed start.
        not_before: Timestamp,
        /// The latest allowed start.
        not_after: Timestamp,
    },
}

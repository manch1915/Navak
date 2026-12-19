//! A cron expression bound to a time zone and an optional window of allowed start times.

use croner::Cron;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::describe::{self, Lang};
use crate::error::ScheduleError;

/// When a task is due: a five-field cron expression read as wall clock time in the task's
/// own time zone, optionally limited to a window of allowed start times.
///
/// The expression follows POSIX/Vixie cron, as Claude Desktop's scheduled tasks do:
/// minute, hour, day of month, month, day of week; no seconds, no year. When both the
/// day of month and the day of week are restricted, either one matching is enough
/// (`0 9 13 * 5` fires on every 13th and on every Friday). `L`, `W` and `#` are accepted.
///
/// # Clock changes
///
/// A start time is a wall clock time, so a daylight saving change can make it vanish
/// (spring forward) or happen twice (fall back). Expressions whose minute and hour fields
/// hold no `*` and no step (`30 1 * * *`, `0 9,18 * * 1-5`) name fixed wall clock times:
///
/// - a time inside a spring-forward gap runs once, at the first instant after the gap
///   (`30 1 * * *` in `Europe/London` on 29 March 2026 runs at 02:00 BST);
/// - a time inside a repeated fall-back hour runs once, on the first pass.
///
/// Expressions with `*` or a step in the minute or hour field (`*/15 * * * *`) are
/// intervals and follow real time: times inside a gap do not exist and are not run;
/// in a repeated hour both passes are run, because both are real quarters of an hour.
#[derive(Debug, Clone)]
pub struct Schedule {
    expr: String,
    cron: Cron,
    tz_name: String,
    tz: TimeZone,
    not_before: Option<Timestamp>,
    not_after: Option<Timestamp>,
}

impl Schedule {
    /// Parses `expr` and resolves `time_zone` (an IANA name such as `Asia/Yerevan`).
    ///
    /// # Errors
    ///
    /// [`ScheduleError::FieldCount`] when the expression does not have exactly five
    /// fields, [`ScheduleError::Expression`] when a field is invalid and
    /// [`ScheduleError::UnknownTimeZone`] when the zone is not in the IANA database.
    pub fn parse(expr: &str, time_zone: &str) -> Result<Self, ScheduleError> {
        let expr = expr.trim();
        let found = expr.split_whitespace().count();
        if found != 5 {
            return Err(ScheduleError::FieldCount {
                expr: expr.to_owned(),
                found,
            });
        }
        let cron = CronParser::builder()
            .seconds(Seconds::Disallowed)
            .year(Year::Disallowed)
            .dom_and_dow(false)
            .fixed_time_rule(FixedTimeRule::NoWildcard)
            .build()
            .parse(expr)
            .map_err(|source| ScheduleError::Expression {
                expr: expr.to_owned(),
                source,
            })?;
        let tz = TimeZone::get(time_zone).map_err(|_| ScheduleError::UnknownTimeZone {
            name: time_zone.to_owned(),
        })?;
        Ok(Self {
            expr: expr.to_owned(),
            cron,
            tz_name: time_zone.to_owned(),
            tz,
            not_before: None,
            not_after: None,
        })
    }

    /// Limits start times to `not_before ..= not_after`; `None` leaves that side open.
    ///
    /// # Errors
    ///
    /// [`ScheduleError::EmptyWindow`] when both bounds are given and `not_before` is
    /// later than `not_after`.
    pub fn with_window(
        mut self,
        not_before: Option<Timestamp>,
        not_after: Option<Timestamp>,
    ) -> Result<Self, ScheduleError> {
        if let (Some(not_before), Some(not_after)) = (not_before, not_after)
            && not_before > not_after
        {
            return Err(ScheduleError::EmptyWindow {
                not_before,
                not_after,
            });
        }
        self.not_before = not_before;
        self.not_after = not_after;
        Ok(self)
    }

    /// The expression as given, without surrounding whitespace.
    pub fn expression(&self) -> &str {
        &self.expr
    }

    /// The IANA name of the task's time zone.
    pub fn time_zone(&self) -> &str {
        &self.tz_name
    }

    /// The earliest allowed start, if any.
    pub fn not_before(&self) -> Option<Timestamp> {
        self.not_before
    }

    /// The latest allowed start, if any.
    pub fn not_after(&self) -> Option<Timestamp> {
        self.not_after
    }

    /// A short description for people, such as `каждый будний день в 09:00` or
    /// `every weekday at 09:00`.
    ///
    /// Common shapes get a phrase of their own; anything else falls back to the cron
    /// library's English description, or in Russian to the expression itself.
    pub fn describe(&self, lang: Lang) -> String {
        describe::describe(&self.expr, &self.cron, lang)
    }

    /// The first start time strictly after `t`, or `None` when there is none (past the
    /// window's end, or an expression that never matches again).
    pub fn next_after(&self, t: Timestamp) -> Option<Timestamp> {
        let (from, inclusive) = match self.not_before {
            Some(not_before) if t < not_before => (not_before, true),
            _ => (t, false),
        };
        let mut next = self.find_next(truncate(from), inclusive)?;
        // A sub-second bound truncates to an earlier whole second; step past it.
        if next < from || (!inclusive && next <= t) {
            next = self.find_next(next, false)?;
        }
        match self.not_after {
            Some(not_after) if next > not_after => None,
            _ => Some(next),
        }
    }

    /// The latest start time at or before `t` that the window allows, or `None`.
    pub fn latest_at_or_before(&self, t: Timestamp) -> Option<Timestamp> {
        let upper = match self.not_after {
            Some(not_after) if not_after < t => not_after,
            _ => t,
        };
        let zoned = truncate(upper).to_zoned_datetime(self.tz.clone());
        let prev = self
            .cron
            .find_previous_occurrence(&zoned, true)
            .ok()?
            .timestamp();
        match self.not_before {
            Some(not_before) if prev < not_before => None,
            _ => Some(prev),
        }
    }

    /// Start times in `(last_seen, now]`, oldest first.
    ///
    /// When `now` is not after `last_seen` (for example the system clock went back) the
    /// iterator is empty, so a start time that was already handled is never yielded again.
    pub fn due_between(&self, last_seen: Timestamp, now: Timestamp) -> DueBetween<'_> {
        DueBetween {
            schedule: self,
            cursor: last_seen,
            now,
        }
    }

    fn find_next(&self, from: Timestamp, inclusive: bool) -> Option<Timestamp> {
        let zoned = from.to_zoned_datetime(self.tz.clone());
        self.cron
            .find_next_occurrence(&zoned, inclusive)
            .ok()
            .map(|z| z.timestamp())
    }
}

/// Iterator over the start times in a half-open range; see [`Schedule::due_between`].
#[derive(Debug, Clone)]
pub struct DueBetween<'a> {
    schedule: &'a Schedule,
    cursor: Timestamp,
    now: Timestamp,
}

impl Iterator for DueBetween<'_> {
    type Item = Timestamp;

    fn next(&mut self) -> Option<Timestamp> {
        if self.cursor >= self.now {
            return None;
        }
        let next = self.schedule.next_after(self.cursor)?;
        if next > self.now {
            self.cursor = self.now;
            return None;
        }
        self.cursor = next;
        Some(next)
    }
}

/// Drops the sub-second part; cron works in whole seconds.
fn truncate(t: Timestamp) -> Timestamp {
    Timestamp::from_second(t.as_second()).unwrap_or(t)
}

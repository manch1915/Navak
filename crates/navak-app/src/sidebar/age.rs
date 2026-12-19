//! How long ago a session was last active, in the few characters a row has.
//!
//! An age rather than a clock time: an age reads the same in every time zone
//! and needs no calendar, and the window has no time zone database (it would
//! be a dependency for one column). The unit is the largest whole one, as in
//! `navak sessions`.

use navak_core::model::Timestamp;

use crate::i18n::Strings;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;
/// Months and years are averages: an age, not a date.
const MONTH: i64 = 30 * DAY;
const YEAR: i64 = 365 * DAY;

/// The age of `then` at `now`, both in milliseconds since the Unix epoch,
/// like "5 мин" or "5m". A time in the future (clocks of two processes
/// disagree) reads as "now".
pub fn age(now: Timestamp, then: Timestamp, strings: &Strings) -> String {
    let elapsed = now.saturating_sub(then);
    let (count, unit) = match elapsed {
        ..MINUTE => return strings.age_now.to_owned(),
        MINUTE..HOUR => (elapsed / MINUTE, strings.age_minutes),
        HOUR..DAY => (elapsed / HOUR, strings.age_hours),
        DAY..WEEK => (elapsed / DAY, strings.age_days),
        WEEK..MONTH => (elapsed / WEEK, strings.age_weeks),
        MONTH..YEAR => (elapsed / MONTH, strings.age_months),
        YEAR.. => (elapsed / YEAR, strings.age_years),
    };
    format!("{count}{}{unit}", strings.age_gap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    const NOW: i64 = 1_764_700_000_000;

    #[test]
    fn the_largest_whole_unit_is_shown() {
        let en = Language::English.strings();
        let cases = [
            (0, "now"),
            (59_999, "now"),
            (MINUTE, "1m"),
            (59 * MINUTE, "59m"),
            (HOUR, "1h"),
            (23 * HOUR + 59 * MINUTE, "23h"),
            (DAY, "1d"),
            (6 * DAY, "6d"),
            (WEEK, "1w"),
            (29 * DAY, "4w"),
            (MONTH, "1mo"),
            (364 * DAY, "12mo"),
            (YEAR, "1y"),
            (3 * YEAR, "3y"),
        ];
        for (ago, text) in cases {
            assert_eq!(age(NOW, NOW - ago, en), text, "{ago} ms ago");
        }
    }

    #[test]
    fn russian_puts_a_space_before_the_unit() {
        let ru = Language::Russian.strings();
        assert_eq!(age(NOW, NOW - 5 * MINUTE, ru), "5 мин");
        assert_eq!(age(NOW, NOW, ru), "сейчас");
    }

    #[test]
    fn a_time_in_the_future_is_now() {
        let en = Language::English.strings();
        assert_eq!(age(NOW, NOW + DAY, en), "now");
    }
}

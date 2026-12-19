//! Human-readable descriptions of schedules in Russian and English.
//!
//! The cron library describes any expression, but only in English and in a mechanical
//! style ("At 09:00, on Monday through Friday"). The shapes people actually write get a
//! phrase of their own here; the rest fall back to the library in English and to the
//! expression itself in Russian.

use croner::Cron;

/// Language of a description.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    /// Russian.
    Ru,
    /// English.
    En,
}

const WEEKDAYS: u8 = 0b011_1110;
const WEEKEND: u8 = 0b100_0001;
const ALL_DAYS: u8 = 0b111_1111;

pub(crate) fn describe(expr: &str, cron: &Cron, lang: Lang) -> String {
    phrase(expr, lang).unwrap_or_else(|| match lang {
        Lang::En => cron.describe(),
        Lang::Ru => format!("по расписанию cron «{expr}»"),
    })
}

fn phrase(expr: &str, lang: Lang) -> Option<String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    let [minute, hour, dom, month, dow] = fields.as_slice() else {
        return None;
    };
    let any = |f: &str| f == "*" || f == "?";

    if any(dom) && any(month) && any(dow) {
        if any(minute) && any(hour) {
            return Some(match lang {
                Lang::Ru => "каждую минуту".to_owned(),
                Lang::En => "every minute".to_owned(),
            });
        }
        if let Some(step) = minute.strip_prefix("*/").and_then(number)
            && any(hour)
        {
            return Some(match lang {
                Lang::Ru => format!("каждые {step} {}", plural_ru(step, MINUTES)),
                Lang::En => format!("every {step} minutes"),
            });
        }
        if let Some(m) = number(minute).filter(|m| *m < 60)
            && any(hour)
        {
            return Some(match lang {
                Lang::Ru => format!("каждый час в :{m:02}"),
                Lang::En => format!("every hour at :{m:02}"),
            });
        }
        if minute == &"0"
            && let Some(step) = hour.strip_prefix("*/").and_then(number)
        {
            return Some(match lang {
                Lang::Ru => format!("каждые {step} {}", plural_ru(step, HOURS)),
                Lang::En => format!("every {step} hours"),
            });
        }
    }

    let times = times(minute, hour, lang)?;
    let (at_ru, at_en) = (format!("в {times}"), format!("at {times}"));

    if any(month) && (any(dom) || dom == &"?") {
        let days = if any(dow) { ALL_DAYS } else { day_set(dow)? };
        return Some(match (days, lang) {
            (ALL_DAYS, Lang::Ru) => format!("каждый день {at_ru}"),
            (ALL_DAYS, Lang::En) => format!("every day {at_en}"),
            (WEEKDAYS, Lang::Ru) => format!("каждый будний день {at_ru}"),
            (WEEKDAYS, Lang::En) => format!("every weekday {at_en}"),
            (WEEKEND, Lang::Ru) => format!("по выходным {at_ru}"),
            (WEEKEND, Lang::En) => format!("every Saturday and Sunday {at_en}"),
            (set, Lang::Ru) if set.count_ones() == 1 => {
                let day = set.trailing_zeros() as usize;
                format!("{} {} {at_ru}", EVERY_RU[day], ACC_RU[day])
            }
            (set, Lang::Ru) => format!("по {} {at_ru}", join(&names(set, &DAT_RU), "и")),
            (set, Lang::En) => format!("every {} {at_en}", join(&names(set, &DAYS_EN), "and")),
        });
    }

    if any(dow) && any(month) {
        if dom == &"L" {
            return Some(match lang {
                Lang::Ru => format!("в последний день каждого месяца {at_ru}"),
                Lang::En => format!("on the last day of every month {at_en}"),
            });
        }
        let day = number(dom).filter(|d| (1..=31).contains(d))?;
        return Some(match lang {
            Lang::Ru => format!("каждый месяц {day}-го числа {at_ru}"),
            Lang::En => format!("on day {day} of every month {at_en}"),
        });
    }

    if any(dow) {
        let day = number(dom).filter(|d| (1..=31).contains(d))?;
        let month = number(month)
            .filter(|m| (1..=12).contains(m))
            .map(|m| m as usize - 1)?;
        return Some(match lang {
            Lang::Ru => format!("каждый год {day} {} {at_ru}", MONTHS_GEN_RU[month]),
            Lang::En => format!("every year on {} {day} {at_en}", MONTHS_EN[month]),
        });
    }
    None
}

/// `09:00` or `09:00 и 18:00` for a single minute and a list of hours.
fn times(minute: &str, hour: &str, lang: Lang) -> Option<String> {
    let m = number(minute).filter(|m| *m < 60)?;
    let mut list = Vec::new();
    for h in hour.split(',') {
        let h = number(h).filter(|h| *h < 24)?;
        list.push(format!("{h:02}:{m:02}"));
    }
    if list.len() > 4 {
        return None;
    }
    Some(join(
        &list,
        match lang {
            Lang::Ru => "и",
            Lang::En => "and",
        },
    ))
}

/// Bit set of weekdays (bit 0 = Sunday) for a day-of-week field of numbers, names,
/// ranges and lists; `None` for anything else (`#`, `L`, steps).
fn day_set(field: &str) -> Option<u8> {
    let mut set = 0u8;
    for part in field.split(',') {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (day(a)?, day(b)?);
                if a > b {
                    return None;
                }
                for d in a..=b {
                    set |= 1 << (d % 7);
                }
            }
            None => set |= 1 << (day(part)? % 7),
        }
    }
    Some(set)
}

fn day(s: &str) -> Option<u8> {
    if let Some(n) = number(s) {
        return (n <= 7).then_some(n as u8);
    }
    let names = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(s))
        .map(|p| p as u8)
}

fn number(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Names of the days in `set`, Monday first and Sunday last.
fn names(set: u8, table: &[&'static str; 7]) -> Vec<String> {
    [1usize, 2, 3, 4, 5, 6, 0]
        .into_iter()
        .filter(|d| set & (1 << d) != 0)
        .map(|d| table[d].to_owned())
        .collect()
}

fn join(items: &[String], and: &str) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} {and} {last}", init.join(", ")),
    }
}

const MINUTES: [&str; 3] = ["минуту", "минуты", "минут"];
const HOURS: [&str; 3] = ["час", "часа", "часов"];

fn plural_ru(n: u32, forms: [&'static str; 3]) -> &'static str {
    let (n10, n100) = (n % 10, n % 100);
    if n10 == 1 && n100 != 11 {
        forms[0]
    } else if (2..=4).contains(&n10) && !(12..=14).contains(&n100) {
        forms[1]
    } else {
        forms[2]
    }
}

const DAYS_EN: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const EVERY_RU: [&str; 7] = [
    "каждое",
    "каждый",
    "каждый",
    "каждую",
    "каждый",
    "каждую",
    "каждую",
];
const ACC_RU: [&str; 7] = [
    "воскресенье",
    "понедельник",
    "вторник",
    "среду",
    "четверг",
    "пятницу",
    "субботу",
];
const DAT_RU: [&str; 7] = [
    "воскресеньям",
    "понедельникам",
    "вторникам",
    "средам",
    "четвергам",
    "пятницам",
    "субботам",
];
const MONTHS_EN: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const MONTHS_GEN_RU: [&str; 12] = [
    "января",
    "февраля",
    "марта",
    "апреля",
    "мая",
    "июня",
    "июля",
    "августа",
    "сентября",
    "октября",
    "ноября",
    "декабря",
];

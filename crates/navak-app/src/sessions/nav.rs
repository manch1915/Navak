//! Keyboard movement over the rows, as pure functions of the row list.

use super::{Row, SessionKey};

/// The first session row after `from`; the first session row of the list
/// when nothing is selected. Headers are skipped, and collapsed groups have
/// no session rows to land on. `None` at the end of the list.
pub fn next_session(rows: &[Row], from: Option<usize>) -> Option<usize> {
    let start = from.map_or(0, |index| index + 1);
    rows.iter()
        .enumerate()
        .skip(start)
        .find(|(_, row)| row.is_session())
        .map(|(index, _)| index)
}

/// The last session row before `from`; the last session row of the list
/// when nothing is selected. `None` at the start of the list.
pub fn previous_session(rows: &[Row], from: Option<usize>) -> Option<usize> {
    let end = from.unwrap_or(rows.len()).min(rows.len());
    rows[..end].iter().rposition(Row::is_session)
}

/// The first row after `from` the keyboard cursor stops on
/// ([`Row::is_stop`]): sessions, projects' headings and "more" rows; the
/// first one when nothing is under the cursor. `None` at the end.
pub fn next_stop(rows: &[Row], from: Option<usize>) -> Option<usize> {
    let start = from.map_or(0, |index| index + 1);
    rows.iter()
        .enumerate()
        .skip(start)
        .find(|(_, row)| row.is_stop())
        .map(|(index, _)| index)
}

/// The last row before `from` the keyboard cursor stops on; the last one
/// when nothing is under the cursor. `None` at the start.
pub fn previous_stop(rows: &[Row], from: Option<usize>) -> Option<usize> {
    let end = from.unwrap_or(rows.len()).min(rows.len());
    rows[..end].iter().rposition(Row::is_stop)
}

/// The session row to select when the one at `from` goes away: the first
/// session after it that `stays`, or else the last one before it.
pub fn neighbour(
    rows: &[Row],
    from: usize,
    stays: impl Fn(SessionKey) -> bool,
) -> Option<SessionKey> {
    let key = |row: &Row| row.session().filter(|key| stays(*key));
    let after = rows.get(from + 1..).unwrap_or_default();
    let before = rows.get(..from.min(rows.len())).unwrap_or_default();
    after
        .iter()
        .find_map(key)
        .or_else(|| before.iter().rev().find_map(key))
}

/// The first index after `from`, going round the end, whose item matches.
/// `from` itself is tried last, so a lone match is found again.
pub fn next_matching<T>(
    items: &[T],
    from: Option<usize>,
    matches: impl Fn(&T) -> bool,
) -> Option<usize> {
    let len = items.len();
    if len == 0 {
        return None;
    }
    let start = from.map_or(0, |index| (index + 1) % len);
    (0..len)
        .map(|step| (start + step) % len)
        .find(|&index| matches(&items[index]))
}

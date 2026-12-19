//! Claude Code's subscription limits in the shared shape of
//! [`navak_core::limits`].
//!
//! Two places carry them:
//! - the `rate_limit_event` of the output stream (`rate_limit_info`), once a
//!   turn at most; documented in the Agent SDK reference as `status`
//!   (`allowed`, `allowed_warning`, `rejected`), `resetsAt`, `utilization`
//!   (0–1) and `rateLimitType`; recordings add `unifiedWindows` with every
//!   window (`docs/protocol-claude.md` §4.7);
//! - the JSON the CLI hands to a status-line command (`rate_limits.five_hour`,
//!   `.seven_day`: `used_percentage` 0–100 and `resets_at`). A session Navak
//!   starts runs no status line, so nothing feeds [`from_status_line`] yet
//!   (`docs/DEBT.md`); it is here so that source reads the same way when it
//!   comes.
//!
//! Both are read leniently: an unknown window is kept under its own name,
//! and an entry that cannot be read is skipped and counted.

use navak_core::limits::{
    LimitSource, LimitWindow, LimitsUpdate, RateLimit, Rejection, share_from_fraction,
    share_from_percent,
};
use navak_core::model::{AgentKind, Timestamp};
use serde_json::Value;

/// The update of one `rate_limit_info` object.
///
/// The window named by `rateLimitType` takes the top-level numbers where its
/// `unifiedWindows` entry has none; `status: "rejected"` is a refusal of that
/// window, effective until the top-level `resetsAt`.
pub fn from_stream_event(info: &Value, received_at: Timestamp) -> LimitsUpdate {
    let mut update = LimitsUpdate::new(AgentKind::Claude);
    let Some(info) = info.as_object() else {
        update.skipped += 1;
        return update;
    };
    let primary = info.get("rateLimitType").and_then(Value::as_str);
    let top_used = reading(info.get("utilization"), share_from_fraction, &mut update);
    let top_reset = reset(info.get("resetsAt"), &mut update);

    let mut seen_primary = false;
    if let Some(windows) = info.get("unifiedWindows") {
        match windows.as_object() {
            Some(windows) => {
                for (name, window) in windows {
                    let Some(window) = window.as_object() else {
                        update.skipped += 1;
                        continue;
                    };
                    let is_primary = primary == Some(name.as_str());
                    seen_primary |= is_primary;
                    let mut used =
                        reading(window.get("utilization"), share_from_fraction, &mut update);
                    let mut resets_at = reset(window.get("resetsAt"), &mut update);
                    if is_primary {
                        used = used.or(top_used);
                        resets_at = resets_at.or(top_reset);
                    }
                    push(&mut update, name, used, resets_at, received_at);
                }
            }
            None if !windows.is_null() => update.skipped += 1,
            None => {}
        }
    }
    if let Some(name) = primary
        && !seen_primary
        && (top_used.is_some() || top_reset.is_some())
    {
        push(&mut update, name, top_used, top_reset, received_at);
    }

    if info.get("status").and_then(Value::as_str) == Some("rejected") {
        let window = primary.map(LimitWindow::from_name);
        let resets_at = top_reset.or_else(|| {
            window.as_ref().and_then(|window| {
                update
                    .windows
                    .iter()
                    .find(|limit| &limit.window == window)
                    .and_then(|limit| limit.resets_at)
            })
        });
        update.rejection = Some(Rejection {
            window,
            resets_at,
            source: LimitSource::StreamEvent,
            received_at,
        });
    }
    update
}

/// The update of the JSON a status-line command receives: every window
/// under `rate_limits` (`five_hour`, `seven_day`, and others such as
/// `spend_limit` by their own names).
pub fn from_status_line(input: &Value, received_at: Timestamp) -> LimitsUpdate {
    let mut update = LimitsUpdate::new(AgentKind::Claude);
    let Some(limits) = input.get("rate_limits") else {
        return update;
    };
    let Some(limits) = limits.as_object() else {
        update.skipped += 1;
        return update;
    };
    for (name, window) in limits {
        let Some(window) = window.as_object() else {
            update.skipped += 1;
            continue;
        };
        let used = reading(
            window.get("used_percentage"),
            share_from_percent,
            &mut update,
        );
        let resets_at = reset(window.get("resets_at"), &mut update);
        let mut limit = window_limit(name, used, resets_at, received_at);
        limit.source = LimitSource::StatusLine;
        if used.is_some() || resets_at.is_some() {
            update.windows.push(limit);
        }
    }
    update
}

fn push(
    update: &mut LimitsUpdate,
    name: &str,
    used: Option<f64>,
    resets_at: Option<i64>,
    received_at: Timestamp,
) {
    if used.is_none() && resets_at.is_none() {
        // Nothing usable; counted already when a field was garbage.
        return;
    }
    update
        .windows
        .push(window_limit(name, used, resets_at, received_at));
}

fn window_limit(
    name: &str,
    used: Option<f64>,
    resets_at: Option<i64>,
    received_at: Timestamp,
) -> RateLimit {
    RateLimit {
        agent: AgentKind::Claude,
        window: LimitWindow::from_name(name),
        used,
        resets_at,
        source: LimitSource::StreamEvent,
        received_at,
    }
}

/// A share from an optional number; a present value that is not a usable
/// number is counted as skipped.
fn reading(
    value: Option<&Value>,
    share: fn(f64) -> Option<f64>,
    update: &mut LimitsUpdate,
) -> Option<f64> {
    match value {
        None | Some(Value::Null) => None,
        Some(value) => {
            let read = value.as_f64().and_then(share);
            if read.is_none() {
                update.skipped += 1;
            }
            read
        }
    }
}

/// A reset time in Unix seconds; a present value that is not a positive
/// whole number is counted as skipped.
fn reset(value: Option<&Value>, update: &mut LimitsUpdate) -> Option<i64> {
    match value {
        None | Some(Value::Null) => None,
        Some(value) => {
            let read = value.as_i64().filter(|seconds| *seconds > 0);
            if read.is_none() {
                update.skipped += 1;
            }
            read
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const AT: Timestamp = 1_796_000_000_000;

    fn window(update: &LimitsUpdate, window: &LimitWindow) -> Option<(Option<f64>, Option<i64>)> {
        update
            .windows
            .iter()
            .find(|limit| &limit.window == window)
            .map(|limit| (limit.used, limit.resets_at))
    }

    #[test]
    fn both_windows_come_from_unified_windows() {
        let update = from_stream_event(
            &json!({"status":"allowed","resetsAt":200,"rateLimitType":"seven_day",
                "unifiedWindows":{"five_hour":{"utilization":0.5,"resetsAt":100},
                                  "seven_day":{"utilization":0.25,"resetsAt":200}}}),
            AT,
        );
        assert_eq!(
            (
                window(&update, &LimitWindow::FiveHour),
                window(&update, &LimitWindow::Week),
                update.rejection.is_none(),
            ),
            (
                Some((Some(0.5), Some(100))),
                Some((Some(0.25), Some(200))),
                true
            )
        );
    }

    #[test]
    fn the_primary_window_falls_back_to_the_top_level_numbers() {
        let update = from_stream_event(
            &json!({"status":"allowed_warning","resetsAt":100,"rateLimitType":"five_hour","utilization":0.9}),
            AT,
        );
        assert_eq!(
            window(&update, &LimitWindow::FiveHour),
            Some((Some(0.9), Some(100)))
        );
    }

    #[test]
    fn a_rejection_names_its_window_and_reset() {
        let update = from_stream_event(
            &json!({"status":"rejected","resetsAt":100,"rateLimitType":"five_hour"}),
            AT,
        );
        assert_eq!(
            update
                .rejection
                .map(|rejection| (rejection.window, rejection.resets_at)),
            Some((Some(LimitWindow::FiveHour), Some(100)))
        );
    }

    #[test]
    fn an_unknown_window_is_kept_as_other() {
        let update = from_stream_event(
            &json!({"status":"allowed","rateLimitType":"seven_day_opus",
                "unifiedWindows":{"seven_day_opus":{"utilization":0.4,"resetsAt":300}}}),
            AT,
        );
        assert_eq!(
            window(&update, &LimitWindow::Other("seven_day_opus".into())),
            Some((Some(0.4), Some(300)))
        );
    }

    #[test]
    fn garbage_entries_are_skipped_and_counted() {
        let update = from_stream_event(
            &json!({"status":"allowed","unifiedWindows":{
                "five_hour":"full","seven_day":{"utilization":"lots","resetsAt":-5},
                "overage":{"utilization":0.1}}}),
            AT,
        );
        assert_eq!((update.skipped, update.windows.len()), (3, 1));
    }

    #[test]
    fn a_non_object_info_is_skipped() {
        let update = from_stream_event(&json!("nope"), AT);
        assert_eq!((update.skipped, update.is_empty()), (1, true));
    }

    #[test]
    fn status_line_percentages_become_shares() {
        let update = from_status_line(
            &json!({"model":{"display_name":"x"},"rate_limits":{
                "five_hour":{"used_percentage":42.0,"resets_at":100},
                "seven_day":{"used_percentage":7,"resets_at":200}}}),
            AT,
        );
        assert_eq!(
            (
                window(&update, &LimitWindow::FiveHour),
                window(&update, &LimitWindow::Week),
                update
                    .windows
                    .iter()
                    .all(|l| l.source == LimitSource::StatusLine),
            ),
            (
                Some((Some(0.42), Some(100))),
                Some((Some(0.07), Some(200))),
                true
            )
        );
    }

    #[test]
    fn status_line_without_limits_is_empty() {
        let update = from_status_line(&json!({"model":{"display_name":"x"}}), AT);
        assert_eq!((update.skipped, update.is_empty()), (0, true));
    }
}

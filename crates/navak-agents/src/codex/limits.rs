//! Codex's subscription limits in the shared shape of
//! [`navak_core::limits`].
//!
//! `codex app-server` reports them two ways (`codex-rs/app-server/README.md`,
//! `app-server-protocol/src/protocol/v2/account.rs`):
//! - `account/rateLimits/read`, a method: `rateLimits` (one bucket, kept for
//!   older clients), `rateLimitsByLimitId` (every bucket by `limitId`, e.g.
//!   `codex`) and `ordinaryUsageAllowed`;
//! - `account/rateLimits/updated`, a notification with one sparse
//!   `rateLimits` snapshot that a client merges into what it read last.
//!
//! A snapshot has up to two windows, `primary` and `secondary`, each with
//! `usedPercent` (0–100), `windowDurationMins` (300 and 10 080 observed) and
//! `resetsAt` (Unix seconds). A window of another bucket than `codex` is kept
//! as an "other" window named `<limitId>:<window>`. A turn that fails with
//! `usageLimitExceeded` is a refusal with no window named.

use std::time::Duration;

use navak_core::event::clip;
use navak_core::limits::{
    LimitSource, LimitWindow, LimitsUpdate, MAX_NAME_BYTES, RateLimit, Rejection,
    share_from_percent,
};
use navak_core::model::{AgentKind, Timestamp};
use serde_json::{Map, Value, json};

use super::connection::Requester;
use crate::Result;

/// The method that reads the limits.
pub const READ_METHOD: &str = "account/rateLimits/read";

/// The notification that reports a change.
pub const UPDATED_NOTIFICATION: &str = "account/rateLimits/updated";

/// The `codexErrorInfo` of a turn refused because a limit is used up.
pub const USAGE_LIMIT_EXCEEDED: &str = "usageLimitExceeded";

/// Buckets of one answer read at most.
const MAX_BUCKETS: usize = 8;

/// The parameters of [`READ_METHOD`]: the account of the given thread's
/// provider, or the default one.
pub fn read_params(thread_id: Option<&str>) -> Value {
    match thread_id {
        Some(thread) => json!({ "threadId": thread }),
        None => json!({}),
    }
}

/// The update of an `account/rateLimits/updated` notification's params.
pub fn from_notification(params: &Value, received_at: Timestamp) -> LimitsUpdate {
    let mut update = LimitsUpdate::new(AgentKind::Codex);
    match params.get("rateLimits") {
        Some(snapshot) => {
            read_snapshot(snapshot, LimitSource::StreamEvent, received_at, &mut update)
        }
        None => update.skipped += 1,
    }
    update
}

/// The update of an `account/rateLimits/read` answer. Every bucket of
/// `rateLimitsByLimitId` when present, otherwise the single `rateLimits`;
/// `ordinaryUsageAllowed: false` is a refusal.
pub fn from_read_reply(answer: &Value, received_at: Timestamp) -> LimitsUpdate {
    let mut update = LimitsUpdate::new(AgentKind::Codex);
    let buckets = answer
        .get("rateLimitsByLimitId")
        .and_then(Value::as_object)
        .filter(|buckets| !buckets.is_empty());
    match buckets {
        Some(buckets) => {
            for (limit_id, snapshot) in buckets.iter().take(MAX_BUCKETS) {
                // The key names the bucket when the snapshot does not.
                let mut snapshot = snapshot.clone();
                if let Some(object) = snapshot.as_object_mut()
                    && object.get("limitId").is_none_or(Value::is_null)
                {
                    object.insert("limitId".to_owned(), Value::String(limit_id.clone()));
                }
                read_snapshot(
                    &snapshot,
                    LimitSource::MethodReply,
                    received_at,
                    &mut update,
                );
            }
        }
        None => match answer.get("rateLimits") {
            Some(snapshot) => {
                read_snapshot(snapshot, LimitSource::MethodReply, received_at, &mut update);
            }
            None => update.skipped += 1,
        },
    }
    if answer.get("ordinaryUsageAllowed").and_then(Value::as_bool) == Some(false)
        && update.rejection.is_none()
    {
        update.rejection = Some(refusal(&update, LimitSource::MethodReply, received_at));
    }
    update
}

/// The refusal a failed turn carries, when its `codexErrorInfo` label (as
/// in [`navak_core::event::TurnSummary::terminal_reason`]) says a limit is
/// used up.
pub fn from_turn_error(label: &str, received_at: Timestamp) -> Option<LimitsUpdate> {
    (label == USAGE_LIMIT_EXCEEDED).then(|| LimitsUpdate {
        rejection: Some(Rejection {
            window: None,
            resets_at: None,
            source: LimitSource::StreamEvent,
            received_at,
        }),
        ..LimitsUpdate::new(AgentKind::Codex)
    })
}

/// Reads the limits now (`account/rateLimits/read`).
///
/// # Errors
/// As [`Requester::request`].
pub async fn read_limits(
    requester: &Requester,
    thread_id: Option<&str>,
    timeout: Duration,
) -> Result<LimitsUpdate> {
    let answer = requester
        .request(READ_METHOD, read_params(thread_id), timeout)
        .await?;
    Ok(from_read_reply(&answer, navak_core::limits::received_now()))
}

fn read_snapshot(
    snapshot: &Value,
    source: LimitSource,
    received_at: Timestamp,
    update: &mut LimitsUpdate,
) {
    let Some(snapshot) = snapshot.as_object() else {
        if !snapshot.is_null() {
            update.skipped += 1;
        }
        return;
    };
    let bucket = snapshot
        .get("limitId")
        .and_then(Value::as_str)
        .filter(|id| *id != "codex");
    let first = update.windows.len();
    for key in ["primary", "secondary"] {
        if let Some(limit) = read_window(snapshot, key, bucket, source, received_at, update) {
            update.windows.push(limit);
        }
    }
    let reached = snapshot
        .get("rateLimitReachedType")
        .is_some_and(|reached| !reached.is_null())
        || snapshot.get("spendControlReached").and_then(Value::as_bool) == Some(true);
    if reached {
        let refusal = refusal_of(&update.windows[first..], source, received_at);
        if update.rejection.is_some() && refusal.window.is_none() {
            // A bucket that names no window adds nothing to one that did.
            return;
        }
        update.rejection = Some(refusal);
    }
}

fn read_window(
    snapshot: &Map<String, Value>,
    key: &str,
    bucket: Option<&str>,
    source: LimitSource,
    received_at: Timestamp,
    update: &mut LimitsUpdate,
) -> Option<RateLimit> {
    let window = snapshot.get(key)?;
    if window.is_null() {
        return None;
    }
    let Some(window) = window.as_object() else {
        update.skipped += 1;
        return None;
    };
    let Some(used) = window
        .get("usedPercent")
        .and_then(Value::as_f64)
        .and_then(share_from_percent)
    else {
        update.skipped += 1;
        return None;
    };
    let resets_at = match window.get("resetsAt") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let read = value.as_i64().filter(|seconds| *seconds > 0);
            if read.is_none() {
                update.skipped += 1;
            }
            read
        }
    };
    let length = window.get("windowDurationMins").and_then(Value::as_i64);
    Some(RateLimit {
        agent: AgentKind::Codex,
        window: window_of(bucket, length),
        used: Some(used),
        resets_at,
        source,
        received_at,
    })
}

fn window_of(bucket: Option<&str>, minutes: Option<i64>) -> LimitWindow {
    let window = minutes.map_or(LimitWindow::Other("window".to_owned()), |minutes| {
        LimitWindow::from_minutes(minutes)
    });
    let Some(bucket) = bucket else {
        return window;
    };
    let name = match window {
        LimitWindow::FiveHour => "five_hour".to_owned(),
        LimitWindow::Week => "seven_day".to_owned(),
        LimitWindow::Other(name) => name,
    };
    LimitWindow::Other(clip(&format!("{bucket}:{name}"), MAX_NAME_BYTES))
}

/// Which window a reached limit is: Codex does not say in a way Navak
/// knows, so it is the full window (the one resetting last when several
/// are full), or none.
fn refusal_of(windows: &[RateLimit], source: LimitSource, received_at: Timestamp) -> Rejection {
    let full = windows
        .iter()
        .filter(|limit| limit.used.is_some_and(|used| used >= 1.0))
        .max_by_key(|limit| limit.resets_at);
    Rejection {
        window: full.map(|limit| limit.window.clone()),
        resets_at: full.and_then(|limit| limit.resets_at),
        source,
        received_at,
    }
}

fn refusal(update: &LimitsUpdate, source: LimitSource, received_at: Timestamp) -> Rejection {
    refusal_of(&update.windows, source, received_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: Timestamp = 1_796_000_000_000;

    fn snapshot(primary: Value, secondary: Value, reached: Value) -> Value {
        json!({"limitId":"codex","limitName":null,"primary":primary,"secondary":secondary,
            "credits":{"hasCredits":false,"unlimited":false,"balance":"0"},
            "planType":"example","rateLimitReachedType":reached})
    }

    fn window(update: &LimitsUpdate, window: &LimitWindow) -> Option<(Option<f64>, Option<i64>)> {
        update
            .windows
            .iter()
            .find(|limit| &limit.window == window)
            .map(|limit| (limit.used, limit.resets_at))
    }

    #[test]
    fn a_notification_gives_both_windows() {
        let update = from_notification(
            &json!({"rateLimits": snapshot(
                json!({"usedPercent":38,"windowDurationMins":300,"resetsAt":100}),
                json!({"usedPercent":32,"windowDurationMins":10080,"resetsAt":200}),
                Value::Null)}),
            AT,
        );
        assert_eq!(
            (
                window(&update, &LimitWindow::FiveHour),
                window(&update, &LimitWindow::Week),
                update.rejection.is_none(),
            ),
            (
                Some((Some(0.38), Some(100))),
                Some((Some(0.32), Some(200))),
                true
            )
        );
    }

    #[test]
    fn a_sparse_notification_reports_only_what_it_has() {
        let update = from_notification(
            &json!({"rateLimits": snapshot(
                json!({"usedPercent":50,"windowDurationMins":300,"resetsAt":100}),
                Value::Null, Value::Null)}),
            AT,
        );
        assert_eq!((update.windows.len(), update.skipped), (1, 0));
    }

    #[test]
    fn a_reached_limit_is_a_refusal_of_the_full_window() {
        let update = from_notification(
            &json!({"rateLimits": snapshot(
                json!({"usedPercent":100,"windowDurationMins":300,"resetsAt":100}),
                json!({"usedPercent":60,"windowDurationMins":10080,"resetsAt":200}),
                json!("primary"))}),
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
    fn an_unusual_window_and_another_bucket_are_kept_as_other() {
        let update = from_notification(
            &json!({"rateLimits":{"limitId":"codex_other",
                "primary":{"usedPercent":5,"windowDurationMins":60,"resetsAt":100}}}),
            AT,
        );
        assert_eq!(
            window(
                &update,
                &LimitWindow::Other("codex_other:60_minutes".into())
            ),
            Some((Some(0.05), Some(100)))
        );
    }

    #[test]
    fn garbage_windows_are_skipped_and_counted() {
        let update = from_notification(
            &json!({"rateLimits": snapshot(
                json!({"usedPercent":"many","windowDurationMins":300}),
                json!(7),
                Value::Null)}),
            AT,
        );
        assert_eq!((update.skipped, update.windows.len()), (2, 0));
    }

    #[test]
    fn a_notification_without_a_snapshot_is_skipped() {
        let update = from_notification(&json!({"unexpected":true}), AT);
        assert_eq!((update.skipped, update.is_empty()), (1, true));
    }

    #[test]
    fn a_read_reply_takes_every_bucket() {
        let update = from_read_reply(
            &json!({"ordinaryUsageAllowed":true,
                "rateLimits": snapshot(json!({"usedPercent":10,"windowDurationMins":300,"resetsAt":100}), Value::Null, Value::Null),
                "rateLimitsByLimitId":{
                    "codex": snapshot(json!({"usedPercent":10,"windowDurationMins":300,"resetsAt":100}), Value::Null, Value::Null),
                    "other": {"primary":{"usedPercent":20,"windowDurationMins":10080,"resetsAt":200}}},
                "accountId":null}),
            AT,
        );
        assert_eq!(
            (
                window(&update, &LimitWindow::FiveHour),
                window(&update, &LimitWindow::Other("other:seven_day".into())),
                update
                    .windows
                    .iter()
                    .all(|l| l.source == LimitSource::MethodReply),
            ),
            (
                Some((Some(0.1), Some(100))),
                Some((Some(0.2), Some(200))),
                true
            )
        );
    }

    #[test]
    fn a_read_reply_without_buckets_uses_the_single_snapshot() {
        let update = from_read_reply(
            &json!({"rateLimits": snapshot(
                json!({"usedPercent":10,"windowDurationMins":300,"resetsAt":100}),
                Value::Null, Value::Null), "rateLimitsByLimitId": null}),
            AT,
        );
        assert_eq!(update.windows.len(), 1);
    }

    #[test]
    fn usage_not_allowed_is_a_refusal() {
        let update = from_read_reply(
            &json!({"ordinaryUsageAllowed":false,"rateLimits": snapshot(
                json!({"usedPercent":100,"windowDurationMins":10080,"resetsAt":200}),
                Value::Null, Value::Null)}),
            AT,
        );
        assert_eq!(
            update.rejection.map(|rejection| rejection.window),
            Some(Some(LimitWindow::Week))
        );
    }

    #[test]
    fn a_turn_over_the_limit_is_a_refusal() {
        assert_eq!(
            (
                from_turn_error(USAGE_LIMIT_EXCEEDED, AT)
                    .and_then(|update| update.rejection)
                    .is_some(),
                from_turn_error("contextWindowExceeded", AT).is_none(),
            ),
            (true, true)
        );
    }

    #[test]
    fn read_params_name_the_thread_when_given() {
        assert_eq!(
            (read_params(Some("t1")), read_params(None)),
            (json!({"threadId":"t1"}), json!({}))
        );
    }
}

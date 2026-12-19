//! Console and network logs of one tab, filled from protocol events, with limits.
//!
//! Both are rings: old entries fall out, so a chatty page cannot grow the engine's memory.
//! Bodies are not stored; they are fetched by id when the agent asks, under a cap.

/// Most console entries kept per tab.
pub const CONSOLE_CAPACITY: usize = 200;
/// Most requests kept per tab.
pub const NETWORK_CAPACITY: usize = 300;
/// Longest console line kept, in characters.
const LINE_CHARS: usize = 500;
/// Longest URL shown in lists, in characters.
const URL_CHARS: usize = 200;

mod network;
pub(crate) use network::NetworkLog;

mod console;
pub(crate) use console::{ConsoleFrame, ConsoleLog};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn network_hides_cookies_and_keeps_a_ring() {
        let mut n = NetworkLog::default();
        let mask = navak_redact::Redactor::new(
            navak_redact::Rules::empty(),
            navak_redact::KnownSecrets::new(),
            navak_redact::Lang::En,
        );
        let p = crate::SitePolicy::empty(crate::Decision::Allow);
        let ctx = crate::TabContext {
            session: "test".into(),
            autonomous: false,
        };
        n.on_event("Network.requestWillBeSent", &json!({"requestId": "r1", "type": "XHR",
            "request": {"method": "POST", "url": "https://a.test/api", "headers": {"Cookie": "sid=abc", "Accept": "*/*"}}}));
        n.on_event("Network.responseReceived", &json!({"requestId": "r1",
            "response": {"url":"https://a.test/api","status": 500, "mimeType": "application/json", "headers": {"Set-Cookie": "sid=def"}}}));
        let Some(e) = n.get("r1", &p, &ctx) else {
            panic!()
        };
        assert_eq!(e.status, Some(500));
        assert!(
            e.request_headers
                .contains(&("Cookie".into(), "‹hidden›".into()))
        );
        assert!(e.request_headers.contains(&("Accept".into(), "*/*".into())));
        assert!(e.response_headers.iter().all(|(_, v)| !v.contains("def")));
        assert!(
            n.list(&p, &ctx, 10, true, &mask)
                .contains("r1 POST 500 XHR https://a.test/api")
        );
        for i in 0..NETWORK_CAPACITY {
            n.on_event(
                "Network.requestWillBeSent",
                &json!({"requestId": format!("x{i}"), "request": {"url": "https://a.test/"}}),
            );
            n.on_event(
                "Network.responseReceived",
                &json!({"requestId":format!("x{i}"), "response":{"url":"https://a.test/"}}),
            );
        }
        assert!(n.get("r1", &p, &ctx).is_none());
        assert!(
            n.list(&p, &ctx, 5, false, &mask)
                .starts_with("[295 older requests not shown]")
        );
    }
}

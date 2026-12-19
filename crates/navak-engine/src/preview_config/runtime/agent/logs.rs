//! Mask complete retained lines and the final MCP representation before a same-generation release.
use super::{DENIED, LOG_BYTES};
use navak_preview::{LogLine, LogStream, PreviewMask};
use navak_redact::LiveRedactor;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Read {
    live: Arc<LiveRedactor>,
    mask: Arc<dyn PreviewMask>,
    generation: u64,
}
impl Read {
    pub(super) fn begin(live: Arc<LiveRedactor>, mask: Arc<dyn PreviewMask>) -> Self {
        let generation = live.known().generation();
        Self {
            live,
            mask,
            generation,
        }
    }

    pub(super) fn project(&self, rows: Vec<LogLine>) -> Result<Value, &'static str> {
        let body = |lines: Vec<Value>| json!({"state":"logs","source":"untrusted_server_output","lines":lines});
        let wire = |value: &Value| json!({"type":"browser_data","data":value}).to_string();
        let mut bytes = wire(&body(Vec::new())).len();
        let safe: Vec<_> = rows
            .into_iter()
            .map(|row| {
                let stream = match row.stream {
                    LogStream::Stdout => "stdout",
                    LogStream::Stderr => "stderr",
                    LogStream::Navak => "navak",
                };
                (row.seq, stream, self.mask.mask_text(&row.text))
            })
            .collect();
        // A known value can span separate records. Inspect complete candidate lines
        // before dropping the oldest ones to fit the wire representation.
        for separator in ["\n", "\r\n"] {
            let joined = safe
                .iter()
                .map(|(_, _, text)| text.as_str())
                .collect::<Vec<_>>()
                .join(separator);
            if self.mask.mask_text(&joined) != joined {
                return Err(DENIED);
            }
        }
        let mut lines = Vec::new();
        for (seq, stream, text) in safe.into_iter().rev() {
            let line = json!({"seq":seq,"stream":stream,"text":text});
            bytes += line.to_string().len() + usize::from(!lines.is_empty());
            if bytes > LOG_BYTES {
                break;
            }
            lines.push(line);
        }
        lines.reverse();
        let value = body(lines);
        let encoded = wire(&value);
        if self.mask.mask_text(&encoded) != encoded {
            return Err(DENIED);
        }
        Ok(value)
    }

    pub(super) fn fits_current_project(
        &self,
        value: &Value,
        file: &navak_preview::config::LaunchFile,
    ) -> bool {
        let wire = json!({"type":"browser_data","data":value}).to_string();
        file.project_mask(self.live.clone()).mask_text(&wire) == wire
    }

    pub(super) fn release(&self, value: Value) -> Option<Value> {
        self.live.known().at_generation(self.generation, |_| value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn devserver_prepared_log_output_is_discarded_when_the_owner_masks_change() {
        let masks = crate::secrets::Masking::detached();
        let live = masks.live().unwrap();
        let read = Read::begin(live.clone(), live);
        let tentative = read
            .project(vec![LogLine {
                seq: 1,
                stream: LogStream::Stdout,
                text: "late-private-fixture".into(),
            }])
            .unwrap();
        let _added = masks.known().scope("late-private-fixture").unwrap();
        assert!(read.release(tentative).is_none());
    }
    #[test]
    fn devserver_log_budget_keeps_complete_recent_lines_in_the_wire_limit() {
        let masks = crate::secrets::Masking::detached();
        let live = masks.live().unwrap();
        let read = Read::begin(live.clone(), live);
        let text = "абв\"".repeat(720);
        let rows = (1..=20)
            .map(|seq| LogLine {
                seq,
                stream: LogStream::Stdout,
                text: text.clone(),
            })
            .collect();
        let body = read.project(rows).unwrap();
        let kept = body["lines"].as_array().unwrap();
        assert!(!kept.is_empty() && kept.len() < 20);
        assert_eq!(kept.last().unwrap()["seq"], 20);
        assert!(kept.iter().all(|v| v["text"] == text));
        assert!(json!({"type":"browser_data","data":body}).to_string().len() <= LOG_BYTES);
    }
    #[test]
    fn devserver_does_not_release_a_known_value_assembled_across_lines() {
        let masks = crate::secrets::Masking::detached();
        for separator in ["\n", "\r\n"] {
            let full = format!("row-part-first{separator}row-part-second");
            let _known = masks.known().scope(&full).unwrap();
            let live = masks.live().unwrap();
            let read = Read::begin(live.clone(), live);
            let rows = ["row-part-first", "row-part-second"]
                .into_iter()
                .enumerate()
                .map(|(index, text)| LogLine {
                    seq: index as u64 + 1,
                    stream: LogStream::Stderr,
                    text: text.into(),
                })
                .collect();
            assert!(read.project(rows).is_err());
        }
    }
    #[test]
    fn devserver_log_mask_added_after_the_database_checkpoint_still_stops_the_reply() {
        let masks = crate::secrets::Masking::detached();
        let live = masks.live().unwrap();
        let read = Read::begin(live.clone(), live);
        let value = read
            .project(vec![LogLine {
                seq: 1,
                stream: LogStream::Stdout,
                text: "late-response-value".into(),
            }])
            .unwrap();
        let staged = read.release(value).unwrap();
        let _added = masks.known().scope("late-response-value").unwrap();
        assert!(read.release(staged).is_none());
    }
}

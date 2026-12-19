//! Newline-delimited framing with a size limit.
//!
//! JSON produced by `serde_json` never contains a raw newline (newlines inside
//! strings are escaped), so `\n` is an unambiguous frame terminator.

use serde::Serialize;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// Default limit for one line in either direction: 8 MiB.
///
/// Large enough for a page of sessions or a long tool result, small enough that
/// a broken peer cannot make the other side buffer without bound.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Why a frame could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The line is longer than the limit.
    #[error("frame exceeds the limit of {limit} bytes")]
    TooLarge {
        /// The limit in bytes.
        limit: usize,
    },
    /// The underlying transport failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The message could not be encoded.
    #[error("cannot encode message: {0}")]
    Encode(#[from] serde_json::Error),
    /// The request did not contain a JSON object.
    #[error("a request must be a JSON object")]
    NotObject,
    /// The object could not be decoded as the requested type.
    #[error("invalid JSON: {0}")]
    Decode(#[source] serde_json::Error),
}

/// Decode one complete object from either a delimited pipe frame or an HTTP body.
/// Both transports also enforce their limit while receiving bytes.
pub fn decode_object<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    max_bytes: usize,
) -> Result<T, FrameError> {
    if bytes.len() > max_bytes {
        return Err(FrameError::TooLarge { limit: max_bytes });
    }
    if bytes.iter().copied().find(|b| !b.is_ascii_whitespace()) != Some(b'{') {
        return Err(FrameError::NotObject);
    }
    serde_json::from_slice(bytes).map_err(FrameError::Decode)
}

/// Receive one bounded frame from a transport. An empty stream between
/// messages is distinct from a message with an empty body.
pub trait FrameTransport {
    /// A transport may return its reusable buffer or its own received bytes.
    type Frame: AsRef<[u8]>;

    /// Reject an oversized frame before collecting the entire message.
    fn receive(
        self,
        limit: usize,
    ) -> impl std::future::Future<Output = Result<Option<Self::Frame>, FrameError>>;
}

/// A newline-delimited input using the connection's existing buffer.
pub struct DelimitedFrame<'a, R> {
    reader: &'a mut R,
    buffer: &'a mut Vec<u8>,
}

impl<'a, R> DelimitedFrame<'a, R> {
    /// Borrow the stream and buffer for exactly one read.
    pub fn new(reader: &'a mut R, buffer: &'a mut Vec<u8>) -> Self {
        Self { reader, buffer }
    }
}

impl<'a, R: AsyncBufRead + Unpin> FrameTransport for DelimitedFrame<'a, R> {
    type Frame = &'a [u8];

    async fn receive(self, limit: usize) -> Result<Option<Self::Frame>, FrameError> {
        let Self {
            reader,
            buffer: buf,
        } = self;
        let max_bytes = limit;
        buf.clear();
        loop {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                return Ok(None);
            }
            let (chunk, done) = match available.iter().position(|&b| b == b'\n') {
                Some(end) => (&available[..end], true),
                None => (available, false),
            };
            if buf.len() + chunk.len() > max_bytes {
                return Err(FrameError::TooLarge { limit: max_bytes });
            }
            buf.extend_from_slice(chunk);
            let consumed = chunk.len() + usize::from(done);
            reader.consume(consumed);
            if done {
                // Tolerate CRLF from hand-written clients.
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
                return Ok(Some(buf.as_slice()));
            }
        }
    }
}

/// Read one line into `buf` (cleared first, terminator stripped).
///
/// Returns `Ok(false)` on a clean end of stream. A partial line at the end of the
/// stream is dropped, because a peer that died mid-write sent nothing usable.
/// The limit is checked while reading, so an oversized line is rejected without
/// being buffered whole.
pub async fn read_frame<R>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<bool, FrameError>
where
    R: AsyncBufRead + Unpin,
{
    Ok(DelimitedFrame::new(reader, buf)
        .receive(max_bytes)
        .await?
        .is_some())
}

/// Capacity a frame buffer keeps between frames. A picture's frame of
/// megabytes is let go once read, not held for the life of the connection.
pub const KEPT_FRAME_CAPACITY: usize = 256 * 1024;

/// Lets go of a buffer that a long frame grew past [`KEPT_FRAME_CAPACITY`].
pub fn release_long_frame(buf: &mut Vec<u8>) {
    if buf.capacity() > KEPT_FRAME_CAPACITY {
        *buf = Vec::new();
    }
}

/// Encode a message as one line, terminator included, checking the limit.
pub fn encode_frame<T: Serialize>(message: &T, max_bytes: usize) -> Result<Vec<u8>, FrameError> {
    let mut line = serde_json::to_vec(message)?;
    if line.len() > max_bytes {
        return Err(FrameError::TooLarge { limit: max_bytes });
    }
    line.push(b'\n');
    Ok(line)
}

/// Rounds of halving the string limit before [`encode_frame_fitting`] gives
/// up: from 4 MiB down to 64 bytes, far below anything an event needs.
const FIT_ROUNDS: u32 = 16;

/// Like [`encode_frame`], but a message over the limit has every string
/// longer than some bound cut (keeping its start and a marker saying how
/// much was left out), and every array longer than a sixteenth of the bound
/// cut to that many items, the bound halving until the line fits.
///
/// Events must always reach clients, and an agent can produce a text of any
/// size (a pasted file, a huge command line). The previews of tool output
/// and user messages are cut with exact metadata earlier; this is the last
/// guard for everything else.
///
/// # Errors
/// [`FrameError::Encode`] when the message cannot be serialized, and
/// [`FrameError::TooLarge`] when even the smallest bound does not make it fit
/// (a message made of very many short strings).
pub fn encode_frame_fitting<T: Serialize>(
    message: &T,
    max_bytes: usize,
) -> Result<Vec<u8>, FrameError> {
    encode_frame_fitting_with(message, max_bytes, &ByteCutter)
}

/// Masks and cuts the strings of a message that is over the frame limit.
///
/// The engine passes one that masks secrets: a cut can split a secret into a piece no rule
/// and no known value matches any more, and the piece would then reach the window as it
/// is. So every string of such a message is masked once, whole, before any is cut. This
/// crate stays free of the masking itself.
pub trait TextCutter: Send + Sync {
    /// `text` as it may leave, or `None` when it may leave as it is. Called once per string
    /// of a message over the limit, before anything is cut.
    fn mask(&self, text: &str) -> Option<String> {
        let _ = text;
        None
    }

    /// `text` (already passed through [`TextCutter::mask`], longer than `max_bytes`) cut to
    /// at most `max_bytes` bytes, on a char boundary. The framing appends how much was cut.
    fn cut(&self, text: &str, max_bytes: usize) -> String {
        text[..floor_char_boundary(text, max_bytes)].to_owned()
    }
}

/// Cuts at the last char boundary at or before the limit; masks nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct ByteCutter;

impl TextCutter for ByteCutter {}

/// The largest char boundary of `text` at or before `max`.
pub fn floor_char_boundary(text: &str, max: usize) -> usize {
    if max >= text.len() {
        return text.len();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// As [`encode_frame_fitting`], with the strings of a message over the limit masked by
/// `cutter` first and the long ones cut by it.
///
/// # Errors
/// As [`encode_frame_fitting`].
pub fn encode_frame_fitting_with<T: Serialize>(
    message: &T,
    max_bytes: usize,
    cutter: &dyn TextCutter,
) -> Result<Vec<u8>, FrameError> {
    match encode_frame(message, max_bytes) {
        Err(FrameError::TooLarge { .. }) => {}
        other => return other,
    }
    // One mask pass over every string, short ones included; the rounds below only cut.
    let mut original = serde_json::to_value(message)?;
    mask_strings(&mut original, cutter);
    if let Ok(line) = encode_frame(&original, max_bytes) {
        return Ok(line);
    }
    let mut bound = max_bytes / 2;
    for _ in 0..FIT_ROUNDS {
        let mut value = original.clone();
        cut_strings(&mut value, bound, cutter);
        if let Ok(line) = encode_frame(&value, max_bytes) {
            tracing::warn!(
                limit = max_bytes,
                string_bound = bound,
                "message over the frame limit: long strings were cut"
            );
            return Ok(line);
        }
        bound /= 2;
    }
    Err(FrameError::TooLarge { limit: max_bytes })
}

fn mask_strings(value: &mut serde_json::Value, cutter: &dyn TextCutter) {
    match value {
        serde_json::Value::String(text) => {
            if let Some(masked) = cutter.mask(text) {
                *text = masked;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                mask_strings(item, cutter);
            }
        }
        serde_json::Value::Object(map) => {
            // Keys are never cut, but they are text too (a tool input keyed by a token).
            let mut masked = serde_json::Map::with_capacity(map.len());
            for (key, mut item) in std::mem::take(map) {
                mask_strings(&mut item, cutter);
                let mut key = cutter.mask(&key).unwrap_or(key);
                // Two keys masked to the same text stay apart, numbered in order.
                if masked.contains_key(&key) {
                    let base = key.clone();
                    let mut n = 2;
                    while masked.contains_key(&key) {
                        key = format!("{base} #{n}");
                        n += 1;
                    }
                }
                masked.insert(key, item);
            }
            *map = masked;
        }
        _ => {}
    }
}

fn cut_strings(value: &mut serde_json::Value, bound: usize, cutter: &dyn TextCutter) {
    match value {
        serde_json::Value::String(text) if text.len() > bound => {
            let mut kept = cutter.cut(text, bound);
            // A cutter that overshoots must not make the message grow back past the bound.
            if kept.len() > bound {
                kept.truncate(floor_char_boundary(&kept, bound));
            }
            let omitted = text.len().saturating_sub(kept.len());
            if omitted > 0 {
                kept.push_str(&format!("…[{omitted} bytes cut]"));
            }
            *text = kept;
        }
        serde_json::Value::Array(items) => {
            // Long arrays (a tool input of numbers) shrink with the bound too,
            // so a message of short values still comes to fit.
            let keep = (bound / 16).max(1);
            if items.len() > keep {
                let omitted = items.len() - keep;
                items.truncate(keep);
                items.push(serde_json::Value::String(format!("…[{omitted} items cut]")));
            }
            for item in items {
                cut_strings(item, bound, cutter);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                cut_strings(item, bound, cutter);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn delimited_and_complete_objects_agree_at_eight_mib() {
        let max = DEFAULT_MAX_FRAME_BYTES;
        for size in [max, max + 1] {
            let mut wire = b"{}".to_vec();
            wire.resize(size, b' ');
            let complete = decode_object::<serde_json::Value>(&wire, max);
            wire.push(b'\n');
            let mut body = Vec::new();
            let line = read_frame(&mut wire.as_slice(), &mut body, max).await;
            if size == max {
                assert!(line.unwrap());
                assert_eq!(
                    complete.unwrap(),
                    decode_object::<serde_json::Value>(&body, max).unwrap()
                );
            } else {
                assert!(matches!(line, Err(FrameError::TooLarge { .. })));
                assert!(matches!(complete, Err(FrameError::TooLarge { .. })));
            }
        }
    }

    async fn frames(input: &[u8], max: usize) -> Vec<Result<String, String>> {
        let mut reader = tokio::io::BufReader::with_capacity(4, input);
        let mut buf = Vec::new();
        let mut out = Vec::new();
        loop {
            match read_frame(&mut reader, &mut buf, max).await {
                Ok(true) => out.push(Ok(String::from_utf8_lossy(&buf).into_owned())),
                Ok(false) => return out,
                Err(err) => {
                    out.push(Err(err.to_string()));
                    return out;
                }
            }
        }
    }

    #[tokio::test]
    async fn read_frame_should_split_lines_across_small_buffers() {
        let got = frames(b"{\"a\":1}\r\n{\"bb\":22}\n", 64).await;

        assert_eq!(
            got,
            [Ok("{\"a\":1}".to_owned()), Ok("{\"bb\":22}".to_owned())]
        );
    }

    #[tokio::test]
    async fn read_frame_should_reject_a_line_over_the_limit() {
        let got = frames(b"0123456789\n", 5).await;

        assert_eq!(got, [Err("frame exceeds the limit of 5 bytes".to_owned())]);
    }

    #[tokio::test]
    async fn a_long_frame_does_not_leave_its_capacity_to_the_next_ones() {
        let mut input = vec![b'x'; 2 << 20];
        input.extend_from_slice(b"\n{}\n");
        let mut reader = tokio::io::BufReader::new(input.as_slice());
        let mut buf = Vec::new();

        assert!(read_frame(&mut reader, &mut buf, 4 << 20).await.unwrap());
        assert_eq!(buf.len(), 2 << 20);
        release_long_frame(&mut buf);
        assert!(read_frame(&mut reader, &mut buf, 4 << 20).await.unwrap());

        assert_eq!(buf, b"{}");
        assert!(
            buf.capacity() <= KEPT_FRAME_CAPACITY,
            "the buffer kept {} bytes after a short frame",
            buf.capacity()
        );
    }

    #[tokio::test]
    async fn read_frame_should_drop_a_partial_last_line() {
        let got = frames(b"{}\n{\"cut", 64).await;

        assert_eq!(got, [Ok("{}".to_owned())]);
    }

    #[test]
    fn encode_frame_should_reject_a_message_over_the_limit() {
        let result = encode_frame(&"x".repeat(100), 10);

        assert!(matches!(result, Err(FrameError::TooLarge { limit: 10 })));
    }

    #[test]
    fn fitting_should_cut_long_strings_until_the_line_fits() {
        let big =
            serde_json::json!({"a": "x".repeat(5_000), "b": ["y".repeat(3_000), "short"], "c": 7});
        let line = encode_frame_fitting(&big, 1_000).unwrap();
        let back: serde_json::Value = serde_json::from_slice(&line).unwrap();
        assert!(line.len() <= 1_001);
        assert_eq!(
            (&back["b"][1], &back["c"]),
            (&serde_json::json!("short"), &serde_json::json!(7))
        );
        assert!(back["a"].as_str().unwrap().ends_with("bytes cut]"));
    }

    #[test]
    fn fitting_should_leave_a_small_message_alone() {
        let small = serde_json::json!({"a": "é".repeat(10)});
        assert_eq!(
            encode_frame_fitting(&small, 1_000).unwrap(),
            encode_frame(&small, 1_000).unwrap()
        );
    }

    /// Stands for the engine's masking cutter: it rewrites every string, and cuts
    /// longer than asked when `self.0` says so.
    struct Upper(usize, std::sync::atomic::AtomicUsize);

    impl TextCutter for Upper {
        fn mask(&self, text: &str) -> Option<String> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(text.to_uppercase())
        }

        fn cut(&self, text: &str, max_bytes: usize) -> String {
            text[..floor_char_boundary(text, max_bytes + self.0)].to_owned()
        }
    }

    #[test]
    fn fitting_with_a_cutter_should_mask_every_string_once_and_never_go_past_the_bound() {
        let big = serde_json::json!({"a": "é".repeat(3_000), "b": "short é"});
        for overshoot in [0, 500] {
            let cutter = Upper(overshoot, std::sync::atomic::AtomicUsize::new(0));
            let line = encode_frame_fitting_with(&big, 1_000, &cutter).unwrap();
            let back: serde_json::Value = serde_json::from_slice(&line).unwrap();
            let text = back["A"].as_str().unwrap();
            assert!(line.len() <= 1_001, "{}", line.len());
            assert!(text.starts_with("ÉÉ"), "{text}");
            assert!(!text.contains('é'), "{text}");
            assert!(text.ends_with("bytes cut]"), "{text}");
            // The short string is masked too, and is not marked as cut.
            assert_eq!(back["B"], "SHORT É");
            // One mask per string and per key, however many rounds the cut took.
            assert_eq!(cutter.1.load(std::sync::atomic::Ordering::Relaxed), 4);
        }
    }

    /// Masking alone makes the message fit.
    struct Shrink;

    impl TextCutter for Shrink {
        fn mask(&self, text: &str) -> Option<String> {
            (text.len() > 100).then(|| "[masked]".to_owned())
        }
    }

    #[test]
    fn a_message_that_fits_once_masked_should_carry_no_cut_marker() {
        let big = serde_json::json!({"a": "x".repeat(3_000), "b": "kept"});
        let line = encode_frame_fitting_with(&big, 1_000, &Shrink).unwrap();
        let text = String::from_utf8(line).unwrap();
        assert!(!text.contains("cut]"), "{text}");
        assert!(text.contains("[masked]") && text.contains("kept"), "{text}");
    }

    /// Masks one word wherever it occurs.
    struct Word;

    impl TextCutter for Word {
        fn mask(&self, text: &str) -> Option<String> {
            text.contains("hidden-word")
                .then(|| text.replace("hidden-word", "[masked]"))
        }
    }

    #[test]
    fn keys_of_a_message_over_the_limit_should_be_masked_and_kept_apart() {
        let big = serde_json::json!({
            "key hidden-word": 1,
            "key [masked]": 2,
            "b": "x".repeat(3_000),
        });
        let line = encode_frame_fitting_with(&big, 1_000, &Word).unwrap();
        let text = String::from_utf8(line).unwrap();
        let back: serde_json::Value = serde_json::from_str(&text).unwrap();

        assert!(!text.contains("hidden-word"), "{text}");
        let map = back.as_object().unwrap();
        assert_eq!(map.len(), 3, "{text}");
        let mut numbers: Vec<i64> = map
            .iter()
            .filter(|(key, _)| key.starts_with("key [masked]"))
            .filter_map(|(_, value)| value.as_i64())
            .collect();
        numbers.sort_unstable();
        assert_eq!(numbers, [1, 2]);
    }

    #[test]
    fn the_byte_cutter_should_stop_on_a_char_boundary() {
        assert_eq!(ByteCutter.cut("€€", 4), "€");
        assert_eq!(ByteCutter.cut("ab", 4), "ab");
    }
}

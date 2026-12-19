//! While an operation is pending, preserve pipelined input and observe cancellation.
use navak_desktop::stdio::MAX_FRAME;
use navak_win::pipe_peer::PipeReaderProbe;
use serde_json::Value;
use std::{
    collections::VecDeque,
    future::{Future, pending},
    io,
    time::Duration,
};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

pub(super) enum Wait<T> {
    Reply(T),
    Cancelled,
    Disconnected,
}

pub(super) struct Input<R> {
    reader: R,
    ahead: VecDeque<u8>,
    eof: bool,
}

impl<R: AsyncBufRead + Unpin> Input<R> {
    pub(super) fn new(reader: R) -> Self {
        Self {
            reader,
            ahead: VecDeque::new(),
            eof: false,
        }
    }

    pub(super) async fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        if let Some(end) = self.ahead.iter().position(|b| *b == b'\n') {
            return Ok(Some(self.ahead.drain(..=end).collect()));
        }
        let mut line: Vec<_> = self.ahead.drain(..).collect();
        if !self.eof {
            let remaining = MAX_FRAME + 1 - line.len();
            (&mut self.reader)
                .take(remaining as u64)
                .read_until(b'\n', &mut line)
                .await?;
            if line.len() > MAX_FRAME {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "MCP frame too large",
                ));
            }
            self.eof = line.last() != Some(&b'\n');
        }
        Ok((!line.is_empty()).then_some(line))
    }

    async fn cancelled(&mut self, id: &Value) -> io::Result<()> {
        let mut frame_start = 0;
        let mut checked = 0;
        loop {
            let bytes = self.ahead.make_contiguous();
            while let Some(end) = bytes[checked..].iter().position(|b| *b == b'\n') {
                let after = checked + end + 1;
                let matching = serde_json::from_slice::<Value>(&bytes[frame_start..after])
                    .is_ok_and(|v| {
                        v.get("id").is_none()
                            && v["method"] == "notifications/cancelled"
                            && v["params"].get("requestId") == Some(id)
                    });
                if matching {
                    self.ahead.drain(frame_start..after);
                    return Ok(());
                }
                frame_start = after;
                checked = after;
            }
            checked = bytes.len();
            // An input half-close still permits replies. A full buffer applies normal backpressure.
            if self.eof || self.ahead.len() == MAX_FRAME {
                return pending().await;
            }
            let data = self.reader.fill_buf().await?;
            if data.is_empty() {
                self.eof = true;
                continue;
            }
            let count = data.len().min(MAX_FRAME - self.ahead.len());
            self.ahead.extend(&data[..count]);
            self.reader.consume(count);
        }
    }

    pub(super) async fn until_result<T>(
        &mut self,
        id: &Value,
        reader: &mut Option<PipeReaderProbe>,
        call: impl Future<Output = T>,
    ) -> io::Result<Wait<T>> {
        let disconnected = async {
            if let Some(probe) = reader {
                while !probe.reader_gone() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            } else {
                pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            result=call=>Ok(Wait::Reply(result)),
            ()=disconnected=>Ok(Wait::Disconnected),
            cancel=self.cancelled(id)=>cancel.map(|()|Wait::Cancelled)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::future::{pending, ready};
    use tokio::io::{AsyncWriteExt, BufReader, duplex};

    #[tokio::test]
    async fn an_input_half_close_preserves_a_ready_reply_and_all_following_frames() {
        let (mut writer, reader) = duplex(MAX_FRAME + 8);
        let mut bytes = vec![b' '; MAX_FRAME];
        bytes[MAX_FRAME - 1] = b'\n';
        writer.write_all(&bytes).await.unwrap();
        writer.write_all(b"{}\n").await.unwrap();
        drop(writer);
        let mut input = Input::new(BufReader::new(reader));
        assert!(matches!(
            input
                .until_result(&json!(1), &mut None, ready(7))
                .await
                .unwrap(),
            Wait::Reply(7)
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), input.cancelled(&json!(1)))
                .await
                .is_err()
        );
        assert_eq!(input.ahead.len(), MAX_FRAME);
        assert_eq!(input.next().await.unwrap(), Some(bytes));
        assert_eq!(input.next().await.unwrap().as_deref(), Some(&b"{}\n"[..]));
        assert!(input.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_matching_cancel_preserves_unrelated_frames_and_partial_tail() {
        let (mut writer, reader) = duplex(512);
        let ping = b"{\"id\":3,\"method\":\"ping\"}\n";
        writer.write_all(ping).await.unwrap();
        writer
            .write_all(b"{\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":7}}\n")
            .await
            .unwrap();
        writer.write_all(b"par").await.unwrap();
        let mut input = Input::new(BufReader::new(reader));
        assert!(matches!(
            input
                .until_result(&json!(7), &mut None, pending::<()>())
                .await
                .unwrap(),
            Wait::Cancelled
        ));
        writer.write_all(b"tial\n").await.unwrap();
        drop(writer);
        assert_eq!(input.next().await.unwrap().as_deref(), Some(&ping[..]));
        assert_eq!(
            input.next().await.unwrap().as_deref(),
            Some(&b"partial\n"[..])
        );
    }
}

//! Response bodies: whole ones, streamed ones that can break off, and paced ones.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Frame;
use tokio::sync::mpsc;
use tokio::time::Sleep;

/// Every response body of the server.
pub(crate) type Body = BoxBody<Bytes, std::io::Error>;

/// A body sent at once.
pub(crate) fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into())
        .map_err(|never: Infallible| match never {})
        .boxed()
}

/// A body fed through a channel; an `Err` item aborts the connection mid-body.
pub(crate) struct ChannelBody {
    rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
}

impl ChannelBody {
    /// The boxed body reading from `rx`.
    pub(crate) fn boxed_from(rx: mpsc::Receiver<Result<Bytes, std::io::Error>>) -> Body {
        Self { rx }.boxed()
    }
}

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        self.rx
            .poll_recv(cx)
            .map(|item| item.map(|chunk| chunk.map(Frame::data)))
    }
}

/// A body that sends `first` and then breaks the connection, as a server does
/// when it dies in the middle of a stream.
pub(crate) fn cut_after(first: Bytes) -> Body {
    let (tx, rx) = mpsc::channel(2);
    tokio::spawn(async move {
        if tx.send(Ok(first)).await.is_err() {
            return;
        }
        // A moment for the first chunk to reach the client before the break.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = tx
            .send(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "stream cut on purpose",
            )))
            .await;
    });
    ChannelBody::boxed_from(rx)
}

/// Counters of the paced streams a server sent, shared by all its connections.
#[derive(Debug, Default)]
pub(crate) struct StreamCounters {
    pub(crate) events_sent: AtomicU64,
    pub(crate) finished: AtomicU64,
    pub(crate) dropped: AtomicU64,
}

/// A stream made one event at a time: `first`, then `count` copies of `middle`, then
/// `last`, with `pause` before every event but the first. Built lazily, so a long stream
/// costs no memory, and counted, so a test can see how far a client let it get.
pub(crate) struct PacedBody {
    first: Option<Bytes>,
    middle: Bytes,
    left: u64,
    last: Option<Bytes>,
    pause: Duration,
    sleep: Option<Pin<Box<Sleep>>>,
    counters: Arc<StreamCounters>,
}

impl PacedBody {
    pub(crate) fn boxed(
        first: Bytes,
        middle: Bytes,
        count: u64,
        last: Bytes,
        pause: Duration,
        counters: Arc<StreamCounters>,
    ) -> Body {
        Self {
            first: Some(first),
            middle,
            left: count,
            last: Some(last),
            pause,
            sleep: None,
            counters,
        }
        .boxed()
    }

    fn done(&self) -> bool {
        self.first.is_none() && self.left == 0 && self.last.is_none()
    }
}

impl hyper::body::Body for PacedBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        if self.done() {
            return Poll::Ready(None);
        }
        if self.first.is_none() && !self.pause.is_zero() {
            let pause = self.pause;
            let sleep = self
                .sleep
                .get_or_insert_with(|| Box::pin(tokio::time::sleep(pause)));
            if sleep.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.sleep = None;
        }
        let next = if let Some(first) = self.first.take() {
            first
        } else if self.left > 0 {
            self.left -= 1;
            self.middle.clone()
        } else {
            self.last.take().unwrap_or_default()
        };
        self.counters.events_sent.fetch_add(1, Ordering::Relaxed);
        Poll::Ready(Some(Ok(Frame::data(next))))
    }
}

impl Drop for PacedBody {
    fn drop(&mut self) {
        let counter = if self.done() {
            &self.counters.finished
        } else {
            &self.counters.dropped
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

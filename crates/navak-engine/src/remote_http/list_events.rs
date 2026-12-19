//! A short SSE exchange. At most one invalidation can wait for a slow reader.
use super::*;
use hyper::body::{Body, Frame};
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::sync::OwnedSemaphorePermit;

const READY: &[u8] = b": ready\n\n";
const CHANGED: &[u8] = b"event: list.changed\ndata: {}\n\n";

type Wait = Pin<Box<dyn Future<Output = bool> + Send>>;

struct Events {
    ready: bool,
    wait: Option<Wait>,
    _permit: OwnedSemaphorePermit,
}

impl Body for Events {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if !std::mem::replace(&mut self.ready, true) {
            return Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(READY)))));
        }
        let Some(wait) = &mut self.wait else {
            return Poll::Ready(None);
        };
        let changed = std::task::ready!(wait.as_mut().poll(cx));
        self.wait = None;
        Poll::Ready(changed.then(|| Ok(Frame::data(Bytes::from_static(CHANGED)))))
    }
}

pub(super) fn response(
    changes: crate::devices::reads::ListChanges,
    permit: OwnedSemaphorePermit,
) -> Reply {
    let wait = async move {
        // End normally before the listener's absolute 15 s connection deadline.
        tokio::time::timeout(Duration::from_secs(9), changes.changed())
            .await
            .unwrap_or(false)
    };
    let mut reply = super::response(StatusCode::OK, "text/event-stream", Bytes::new());
    *reply.body_mut() = Events {
        ready: false,
        wait: Some(Box::pin(wait)),
        _permit: permit,
    }
    .boxed_unsync();
    reply.headers_mut().insert(
        "x-accel-buffering",
        hyper::header::HeaderValue::from_static("no"),
    );
    reply
}

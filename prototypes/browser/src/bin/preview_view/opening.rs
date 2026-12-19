//! Separate the single Open answer from the subsequent process-exit acknowledgement.
use std::fmt;

use anyhow::Result;

use super::{Closed, Refused, wire::Reply};

pub(super) enum OpenReply {
    Pending,
    Ready,
    BrokenPipe,
}

pub(super) enum Exit {
    Closed,
    SilentFailure,
}

fn code(error: &anyhow::Error) -> &'static str {
    error
        .downcast_ref::<Refused>()
        .map_or("runtime", |err| err.0)
}

// Retain the underlying close error for callers operating on an already-open tab.
#[derive(Debug)]
struct ControllerCloseFailed(&'static str);

impl fmt::Display for ControllerCloseFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("preview controller could not close")
    }
}

pub(super) fn after_controller_close<T>(result: Result<T>, closed: Result<()>) -> Result<T> {
    match closed {
        Ok(()) => result,
        Err(close_error) => {
            let original = result.as_ref().err().filter(|e| !e.is::<Closed>());
            let reason = original.map_or_else(|| code(&close_error), code);
            Err(close_error.context(ControllerCloseFailed(reason)))
        }
    }
}

impl OpenReply {
    pub(super) fn ready(
        &mut self,
        reply: Reply,
        emit: impl FnOnce(Reply) -> Result<()>,
    ) -> Result<()> {
        *self = Self::BrokenPipe;
        emit(reply)?;
        *self = Self::Ready;
        Ok(())
    }

    pub(super) fn finish(
        self,
        result: Result<()>,
        emit: impl FnOnce(Reply) -> Result<()>,
        wait_for_exit: impl FnOnce() -> Result<()>,
        close_requested: impl FnOnce() -> bool,
    ) -> Result<Exit> {
        if let Self::Pending = self
            && let Err(error) = &result
            && !error.is::<Closed>()
        {
            let failed_close = error.downcast_ref::<ControllerCloseFailed>();
            let reason = failed_close.map_or_else(|| code(error), |failure| failure.0);
            let sent = emit(Reply::Error { code: reason });
            let exited = wait_for_exit();
            return Ok(
                if sent.is_ok() && exited.is_ok() && failed_close.is_none() && close_requested() {
                    Exit::Closed
                } else {
                    Exit::SilentFailure
                },
            );
        }
        let exited = wait_for_exit();
        if matches!(self, Self::BrokenPipe) {
            return Ok(Exit::SilentFailure);
        }
        exited?;
        result.map(|()| Exit::Closed)
    }
}

impl Exit {
    pub(super) fn report(result: Result<Self>, emit: impl FnOnce(Reply) -> Result<()>) -> bool {
        let (success, reply) = match result {
            Ok(Self::SilentFailure) => return false,
            Ok(Self::Closed) => (true, Reply::Closed),
            Err(e) if e.is::<Closed>() => (true, Reply::Closed),
            Err(e) => (false, Reply::Error { code: code(&e) }),
        };
        emit(reply).is_ok() && success
    }
}

#[cfg(test)]
mod tests;

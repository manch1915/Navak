use std::cell::{Cell, RefCell};
use std::io;

use super::*;
use crate::wire::write_reply;

fn timeout() -> anyhow::Error {
    Refused("timeout").into()
}

fn browser_exit() -> anyhow::Error {
    Refused("browser_exit").into()
}

fn ready() -> Reply {
    Reply::Ready {
        browser_pid: 5,
        agent_geometry_v1: None,
        agent_snapshot_v1: None,
    }
}

#[test]
fn open_refusal_is_flushed_before_wait_and_only_confirmed_exit_acknowledges_close() {
    for controller_closed in [true, false] {
        for browser_exited in [true, false] {
            let output = RefCell::new(Vec::new());
            let emit = |reply| write_reply(&mut *output.borrow_mut(), reply);
            let result = after_controller_close(
                Err(timeout()),
                controller_closed.then_some(()).ok_or_else(browser_exit),
            );
            let terminal = OpenReply::Pending.finish(
                result,
                emit,
                || {
                    assert_eq!(
                        &*output.borrow(),
                        b"{\"op\":\"error\",\"code\":\"timeout\"}\n"
                    );
                    browser_exited.then_some(()).ok_or_else(browser_exit)
                },
                || true,
            );
            let clean = controller_closed && browser_exited;
            assert_eq!(Exit::report(terminal, emit), clean);
            let expected: &[u8] = if clean {
                b"{\"op\":\"error\",\"code\":\"timeout\"}\n{\"op\":\"closed\"}\n"
            } else {
                b"{\"op\":\"error\",\"code\":\"timeout\"}\n"
            };
            assert_eq!(&*output.borrow(), expected);
        }
    }
}

#[test]
fn losing_the_output_pipe_during_ready_or_refusal_still_waits_and_never_retries_the_frame() {
    for writing_ready in [true, false] {
        let (reader, mut writer) = io::pipe().unwrap();
        drop(reader);
        let mut opening = OpenReply::Pending;
        let writes = Cell::new(0);
        let mut emit = |reply| {
            writes.set(writes.get() + 1);
            write_reply(&mut writer, reply)
        };
        let result = if writing_ready {
            opening.ready(ready(), &mut emit)
        } else {
            Err(timeout())
        };
        assert!(result.is_err());
        let waited = Cell::new(false);
        let terminal = opening.finish(
            result,
            emit,
            || {
                assert_eq!(writes.get(), 1);
                waited.set(true);
                Ok(())
            },
            || panic!("closed output cannot acknowledge Close"),
        );
        assert!(!Exit::report(terminal, |_| panic!(
            "second frame on broken pipe"
        )));
        assert!(waited.get());
    }
}

#[test]
fn closing_during_open_and_after_ready_keeps_the_existing_exit_handshake() {
    for already_ready in [true, false] {
        for confirmed in [true, false] {
            let mut opening = OpenReply::Pending;
            let output = RefCell::new(Vec::new());
            let emit = |reply| write_reply(&mut *output.borrow_mut(), reply);
            if already_ready {
                opening.ready(ready(), emit).unwrap();
            }
            let before = output.borrow().clone();
            let terminal = opening.finish(
                Err(Closed.into()),
                emit,
                || {
                    assert_eq!(*output.borrow(), before);
                    confirmed.then_some(()).ok_or_else(browser_exit)
                },
                || panic!("Close already handled"),
            );
            assert_eq!(Exit::report(terminal, emit), confirmed);
            let expected: &[u8] = if confirmed {
                b"{\"op\":\"closed\"}\n"
            } else {
                b"{\"op\":\"error\",\"code\":\"browser_exit\"}\n"
            };
            assert_eq!(&output.borrow()[before.len()..], expected);
        }
    }
}

#[test]
fn a_confirmed_exit_without_a_close_request_leaves_only_the_original_open_refusal() {
    let output = RefCell::new(Vec::new());
    let emit = |reply| write_reply(&mut *output.borrow_mut(), reply);
    let terminal = OpenReply::Pending.finish(Err(timeout()), emit, || Ok(()), || false);
    assert!(!Exit::report(terminal, emit));
    assert_eq!(
        &*output.borrow(),
        b"{\"op\":\"error\",\"code\":\"timeout\"}\n"
    );
}

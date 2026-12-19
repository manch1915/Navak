//! A hidden controller with its own private Agent profile and document-scoped event receiver.

use super::*;
use crate::snapshot_wire::{MAX_CDP, Tree};
use crate::{
    AgentAction,
    agent_wire::{Data, Step},
    cdp_allowlist::Caller,
    cdp_method,
};
use serde_json::{Value, json};
use std::num::NonZeroU64;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, DevToolsProtocolEventReceivedEventHandler,
};

pub(in crate::view) struct PrivateTab<'a> {
    tab: Tab<'a>,
    proof: Cell<Option<(NonZeroU64, NonZeroU64)>>,
    subscriptions: Vec<Signal>,
    updated: Rc<Cell<Option<NonZeroU64>>>,
    resized: Rc<Cell<Option<NonZeroU64>>>,
}

struct Signal {
    receiver: ICoreWebView2DevToolsProtocolEventReceiver,
    token: i64,
}
impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: this receiver and event token were paired on the current browser STA.
        let _ = unsafe {
            self.receiver
                .remove_DevToolsProtocolEventReceived(self.token)
        };
    }
}

pub(in crate::view) fn close(tab: &mut Option<PrivateTab<'_>>) -> Result<()> {
    if let Some(mut tab) = tab.take() {
        tab.subscriptions.clear();
        tab.tab.session.controller.close()?;
    }
    Ok(())
}

fn read_tree(
    view: &ICoreWebView2,
    origin: &wire::LocalOrigin,
    deadline: Instant,
    mut poll: impl FnMut() -> Result<()>,
) -> Result<Tree> {
    // These subscriptions exist only for a confirmed read. Their payloads can
    // contain input values; the callback observes just the fact of a mutation.
    let changed = Rc::new(Cell::new(false));
    let mut subscriptions = Vec::new();
    for method in [
        "DOM.documentUpdated",
        "DOM.attributeModified",
        "DOM.attributeRemoved",
        "DOM.childNodeInserted",
        "DOM.childNodeRemoved",
        "DOM.childNodeCountUpdated",
        "DOM.characterDataModified",
    ] {
        let seen = changed.clone();
        // SAFETY: each receiver and its token are released on the same private STA.
        unsafe {
            let receiver = view.GetDevToolsProtocolEventReceiver(&HSTRING::from(method))?;
            let mut token = 0;
            receiver.add_DevToolsProtocolEventReceived(
                &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, _| {
                    seen.set(true);
                    Ok(())
                })),
                &mut token,
            )?;
            subscriptions.push(Signal { receiver, token });
        }
    }
    let mut call = |method: &'static str, params: &str| -> Result<Value> {
        poll()?;
        let (sent, received) = channel();
        let callback =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, raw| {
                let value = status.ok().and_then(|_| {
                    (raw.len() <= MAX_CDP)
                        .then(|| serde_json::from_str(&raw).ok())
                        .flatten()
                });
                let _ = sent.send(value);
                Ok(())
            }));
        // SAFETY: only the two fixed reads on this verified private controller are submitted.
        unsafe {
            view.CallDevToolsProtocolMethod(
                &cdp_method::checked(Caller::Agent, method)?,
                &HSTRING::from(params),
                &callback,
            )?;
        }
        wait(&received, deadline, &mut poll)?.ok_or_else(|| Refused("snapshot").into())
    };
    let layout = call("DOMSnapshot.captureSnapshot", r#"{"computedStyles":[]}"#)?;
    let (_, frame, document_url) = Tree::document(&layout).ok_or(Refused("snapshot"))?;
    let committed = origin
        .display_address(&browser_proto::artifact_policy::url(view)?)
        .ok_or(Refused("navigation"))?;
    let captured = origin
        .display_address(document_url)
        .ok_or(Refused("navigation"))?;
    ensure!(
        captured.split('#').next() == committed.split('#').next(),
        Refused("navigation")
    );
    let ax = call(
        "Accessibility.getFullAXTree",
        &json!({"frameId":frame}).to_string(),
    )?;
    pump(Duration::ZERO);
    poll()?;
    ensure!(!changed.get(), Refused("snapshot"));
    Tree::from_native(&ax, &layout).ok_or_else(|| Refused("snapshot").into())
}

pub(in crate::view) fn pin_result(
    private: Option<&PrivateTab<'_>>,
    expected: NonZeroU64,
    control: &Control,
    browser: u32,
) -> Result<()> {
    let candidate = private.and_then(|p| {
        let (doc, ticket) = p.proof.get()?;
        (ticket == expected
            && !p.tab.fault.get()
            && p.tab.session.verify_action(&p.tab.view, browser).is_ok())
        .then_some((p, doc))
    });
    let Some((private, doc)) = candidate else {
        return wire::emit(Reply::Agent {
            data: Data::Expired {},
        });
    };
    let Some(pin) = private.tab.session.history_move.pin(doc) else {
        return wire::emit(Reply::Agent {
            data: Data::Expired {},
        });
    };
    wire::emit(Reply::Agent {
        data: Data::Applied {},
    })?;
    control.wait_release(NonZeroU64::MIN, expected, &private.tab.fault)?;
    drop(pin);
    wire::emit(Reply::DocumentReleased {
        tab: NonZeroU64::MIN,
        document: expected,
    })
}

pub(in crate::view) fn apply<'a>(
    slot: &mut Option<PrivateTab<'a>>,
    project: &Project<'a>,
    browser: u32,
    action: AgentAction,
    rect: [i32; 4],
    deadline: Instant,
    mut poll: impl FnMut() -> Result<()>,
) -> Result<Data> {
    ensure!(
        matches!(project.profile, Profile::Owner),
        Refused("profile")
    );
    if matches!(action, AgentAction::Close) {
        close(slot)?;
        return Ok(Data::Applied {});
    }
    poll()?;
    if slot.is_none() {
        ensure!(matches!(action, AgentAction::Open), Refused("protocol"));
        let private = Project {
            host: project.host,
            env: project.env,
            udf: project.udf,
            profile: Profile::PrivateAgent,
            origin: project.origin.clone(),
        };
        let tab = private.open(1, None, deadline, &mut poll)?;
        let updated = Rc::new(Cell::new(None));
        let resized = Rc::new(Cell::new(None));
        let mut subscriptions = Vec::with_capacity(2);
        // The two signals carry no page text. Coalesce repeated notifications only for
        // this controller and the document that was current in its STA callback.
        for (name, received) in [
            ("DOM.documentUpdated", updated.clone()),
            ("Page.frameResized", resized.clone()),
        ] {
            let history = tab.session.history_move.clone();
            let failed = tab.fault.clone();
            // SAFETY: the receiver and closure are owned by the private controller on its STA.
            unsafe {
                let receiver = tab
                    .view
                    .GetDevToolsProtocolEventReceiver(&HSTRING::from(name))?;
                let mut token = 0;
                receiver.add_DevToolsProtocolEventReceived(
                    &DevToolsProtocolEventReceivedEventHandler::create(Box::new(
                        move |_, event| {
                            let valid = event
                                .and_then(|args| {
                                    policy::string(|out| args.ParameterObjectAsJson(out)).ok()
                                })
                                .is_some_and(|raw| {
                                    raw.len() <= 32
                                        && serde_json::from_str::<Value>(&raw).is_ok_and(|params| {
                                            params
                                                .as_object()
                                                .is_some_and(|object| object.is_empty())
                                        })
                                });
                            if valid {
                                received.set(history.frame_revision());
                            } else {
                                failed.set(true);
                            }
                            Ok(())
                        },
                    )),
                    &mut token,
                )?;
                subscriptions.push(Signal { receiver, token });
            }
        }
        *slot = Some(PrivateTab {
            tab,
            proof: Cell::new(None),
            subscriptions,
            updated,
            resized,
        });
    }
    let private = slot.as_ref().ok_or(Refused("profile"))?;
    let tab = &private.tab;
    if matches!(action, AgentAction::Open) {
        // Responsive mode uses the owner's available viewport without presenting this controller.
        poll()?;
        let [_, _, width, height] = rect;
        // SAFETY: the private controller is hidden and owned by this STA.
        unsafe {
            tab.session.controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: width.max(1),
                bottom: height.max(1),
            })?;
        }
    }
    let verify = || -> Result<NonZeroU64> {
        ensure!(!tab.fault.get(), Refused("runtime"));
        tab.session.verify_action(&tab.view, browser)?;
        tab.session
            .history_move
            .frame_revision()
            .ok_or_else(|| Refused("navigation").into())
    };
    let document = verify()?;
    let ticket = match private.proof.get() {
        Some((prior, ticket)) if prior == document => ticket,
        _ => {
            // A reopened private controller starts its native revision counter afresh.
            // The wire proof must not be reusable even when a new page gets the same revision.
            thread_local! {static LAST:Cell<u64>=const {Cell::new(0)};}
            let ticket = LAST
                .with(|last| {
                    let next = last.get().checked_add(1)?;
                    last.set(next);
                    NonZeroU64::new(next)
                })
                .ok_or(Refused("navigation"))?;
            private.proof.set(Some((document, ticket)));
            ticket
        }
    };
    let AgentAction::Step(expected, step) = action else {
        return Ok(Data::Document { revision: ticket });
    };
    ensure!(ticket == expected, Refused("navigation"));
    let data = match step {
        Step::Snapshot => Data::Snapshot {
            tree: read_tree(&tab.view, &project.origin, deadline, || {
                poll()?;
                ensure!(verify()? == document, Refused("navigation"));
                Ok(())
            })?,
        },
        Step::PinSnapshot => return Err(Refused("protocol").into()),
        Step::NextEvent => {
            if private.updated.take() == Some(document) {
                Data::DocumentUpdated {}
            } else if private.resized.take() == Some(document) {
                Data::FrameResized {}
            } else {
                Data::NoEvent {}
            }
        }
        Step::History => {
            let cursor = history::Cursor::read(&tab.view, deadline, &mut poll)?
                .ok_or(Refused("navigation"))?;
            let url = browser_proto::artifact_policy::url(&tab.view)?;
            ensure!(
                url.len() <= 2048 && project.origin.display_address(&url).is_some(),
                Refused("navigation")
            );
            Data::History {
                entry: cursor.current,
                url,
            }
        }
        step => {
            let (name, params) = match step {
                Step::EnablePage => ("Page.enable", json!({})),
                Step::EnableDom => ("DOM.enable", json!({})),
                Step::EnableAccessibility => ("Accessibility.enable", json!({})),
                Step::Layout => ("Page.getLayoutMetrics", json!({})),
                Step::Responsive => ("Emulation.clearDeviceMetricsOverride", json!({})),
                Step::Phone | Step::Tablet => {
                    let (w, h) = if matches!(step, Step::Phone) {
                        wire::Preset::Phone
                    } else {
                        wire::Preset::Tablet
                    }
                    .dimensions()
                    .ok_or(Refused("protocol"))?;
                    (
                        "Emulation.setDeviceMetricsOverride",
                        json!({"width":w,"height":h,"mobile":true,"deviceScaleFactor":1}),
                    )
                }
                Step::TouchOn | Step::TouchOff => (
                    "Emulation.setTouchEmulationEnabled",
                    json!({"enabled":matches!(step,Step::TouchOn)}),
                ),
                _ => return Err(Refused("protocol").into()),
            };
            let (sent, received) = channel();
            let callback = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                move |status, reply| {
                    let value = status.ok().and_then(|_| {
                        (reply.len() <= 8192)
                            .then(|| serde_json::from_str::<Value>(&reply).ok())
                            .flatten()
                    });
                    let _ = sent.send(value);
                    Ok(())
                },
            ));
            poll()?;
            // SAFETY: a fixed allowlisted method and locally built parameters on the verified Agent view's STA.
            unsafe {
                tab.view.CallDevToolsProtocolMethod(
                    &cdp_method::checked(Caller::Agent, name)?,
                    &HSTRING::from(params.to_string()),
                    &callback,
                )?;
            }
            let result = wait(&received, deadline, &mut poll)?.ok_or(Refused("runtime"))?;
            if matches!(step, Step::Layout) {
                let dim = |key: &str| -> Result<u32> {
                    let n = result["cssLayoutViewport"][key]
                        .as_u64()
                        .filter(|n| (1..=65535).contains(n))
                        .ok_or(Refused("runtime"))?;
                    Ok(n as u32)
                };
                Data::Layout {
                    width: dim("clientWidth")?,
                    height: dim("clientHeight")?,
                }
            } else {
                ensure!(
                    result.as_object().is_some_and(|v| v.is_empty()),
                    Refused("runtime")
                );
                Data::Applied {}
            }
        }
    };
    poll()?;
    ensure!(verify()? == document, Refused("navigation"));
    Ok(data)
}

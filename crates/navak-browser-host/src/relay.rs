//! The relay loop: browser frames in, engine messages out, and back.
//!
//! Tests drive [`EnginePort`] through local channels. The Windows binary uses its installed
//! stop port. Other platforms use [`NoEngine`]. The relay answers `ping` itself: the extension
//! pings every 20 s to keep its service worker awake, and that must work even while the
//! host is reconnecting to the engine.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use navak_browser_proto::Id;
use navak_browser_proto::chunks::{
    CAPABILITY, ChunkError, DELIVERY_CAPABILITY, Part, split_command, split_delivery,
};
use serde_json::{Value, json};
use thiserror::Error;

use crate::frame::{FrameError, MAX_FROM_BROWSER, read_frame, write_frame};

/// Exit code: the browser closed stdin (normal end).
pub const EXIT_OK: u8 = 0;
/// Exit code: started by something other than our extension.
pub const EXIT_FOREIGN_CALLER: u8 = 2;
/// Exit code: no engine within the retry window.
pub const EXIT_ENGINE_UNAVAILABLE: u8 = 3;
/// Exit code: the browser sent a frame that could not be read.
pub const EXIT_BAD_FRAME: u8 = 4;
/// Exit code: writing to the browser failed.
pub const EXIT_BROWSER_GONE: u8 = 5;

/// Both directions of one engine connection, as JSON messages.
///
/// Dropping `to_engine` tells the engine the browser is gone; the engine closing its end
/// of `from_engine` tells the host the engine is gone.
#[derive(Debug)]
pub struct EngineChannel {
    /// Messages from the browser to the engine.
    pub to_engine: Sender<Value>,
    /// Messages from the engine to the browser.
    pub from_engine: Receiver<Value>,
}

/// Why connecting to the engine failed.
#[derive(Debug, Error)]
pub enum PortError {
    /// The engine is not running or refused the connection.
    #[error("engine unavailable: {0}")]
    Unavailable(String),
}

/// Opens connections to the engine.
pub trait EnginePort {
    /// One connection attempt; the relay decides when to retry.
    fn connect(&mut self) -> Result<EngineChannel, PortError>;
}

/// Port used until the engine pipe client is wired in: never connects.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoEngine;

impl EnginePort for NoEngine {
    fn connect(&mut self) -> Result<EngineChannel, PortError> {
        Err(PortError::Unavailable("engine bridge not wired".to_owned()))
    }
}

/// How hard the host tries to reach the engine before exiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Connection attempts, the first one immediate.
    pub attempts: u32,
    /// Pause between attempts.
    pub interval: Duration,
}

impl Default for RetryPolicy {
    /// Three attempts two seconds apart: the host gives up within five seconds, and the
    /// extension retries on its own alarm, so a host without an engine does not linger.
    fn default() -> Self {
        Self {
            attempts: 3,
            interval: Duration::from_secs(2),
        }
    }
}

/// Why the relay ended.
#[derive(Debug)]
pub enum HostExit {
    /// The browser closed stdin.
    BrowserClosed,
    /// The engine could not be reached within the retry window.
    EngineUnavailable,
    /// The browser sent an unreadable frame; the stream cannot be resynchronised.
    BadFrame(FrameError),
    /// Writing to the browser failed.
    BrowserGone(FrameError),
}

impl HostExit {
    /// Process exit code for this ending.
    pub fn code(&self) -> u8 {
        match self {
            HostExit::BrowserClosed => EXIT_OK,
            HostExit::EngineUnavailable => EXIT_ENGINE_UNAVAILABLE,
            HostExit::BadFrame(_) => EXIT_BAD_FRAME,
            HostExit::BrowserGone(_) => EXIT_BROWSER_GONE,
        }
    }
}

enum Event {
    Browser(Value),
    BrowserEnd(Option<FrameError>),
    Engine(u64, Value),
    EngineEnd(u64),
}

/// Runs the relay until the browser closes stdin or the engine cannot be reached.
pub fn run<R, W>(
    input: R,
    output: &mut W,
    port: &mut dyn EnginePort,
    policy: &RetryPolicy,
) -> HostExit
where
    R: Read + Send + 'static,
    W: Write,
{
    let (tx, rx) = mpsc::channel();
    spawn_browser_reader(input, tx.clone());

    let mut generation = 0u64;
    let mut peer = Peer::default();
    let Some(channel) = connect_with_retry(port, policy) else {
        let _ = write_frame(output, &status("unavailable"));
        return HostExit::EngineUnavailable;
    };
    let mut engine = attach(channel, generation, tx.clone());
    if let Err(e) = write_frame(output, &status("connected")) {
        return HostExit::BrowserGone(e);
    }

    while let Ok(event) = rx.recv() {
        match event {
            Event::Browser(mut message) => {
                if message["type"] == "hello" && peer.stopped && message["stopped"] != true {
                    // Bring an older client back to the stop held across engine reconnect.
                    let stop = json!({"type":"stop","scope":"all","reason":"host"});
                    if let Err(e) = write_frame(output, &stop) {
                        return HostExit::BrowserGone(e);
                    }
                }
                if message["type"] == "hello"
                    && message.get("stopped").is_some()
                    && message["stopped"] != false
                {
                    peer.cancel_pending(&engine);
                }
                if !peer.browser(&mut message) {
                    continue;
                }
                if message["type"] == "stop" {
                    peer.cancel_pending(&engine);
                    if peer.paired && peer.stop_id.is_some() {
                        peer.owner_link = Some(uuid::Uuid::new_v4().to_string());
                        let guard = json!({"type":"stop_guard","owner_link":peer.owner_link,"stop_id":peer.stop_id});
                        if let Err(e) = write_frame(output, &guard) {
                            return HostExit::BrowserGone(e);
                        }
                    }
                }
                if message["type"] == "hello" && peer.parts {
                    let accepted = json!({"type":"transport","capability":CAPABILITY});
                    if let Err(error) = write_frame(output, &accepted) {
                        return HostExit::BrowserGone(error);
                    }
                }
                if message["type"] == "hello" && peer.delivery_metadata {
                    let accepted = json!({"type":"transport","capability":DELIVERY_CAPABILITY});
                    if let Err(error) = write_frame(output, &accepted) {
                        return HostExit::BrowserGone(error);
                    }
                }
                if message.get("type").and_then(Value::as_str) == Some("ping") {
                    let pong = json!({"type": "pong", "id": message.get("id"), "engine": true});
                    if let Err(e) = write_frame(output, &pong) {
                        return HostExit::BrowserGone(e);
                    }
                    continue;
                }
                let resuming = message["type"] == "resume";
                if engine.send(message).is_err() {
                    // Consent, pairing and data belong to the old link. The extension
                    // sends a fresh hello when it sees the replacement connected.
                    peer.stopped |= resuming;
                    peer.reset_engine();
                    match reconnect(output, port, policy, &mut generation, &tx) {
                        Ok(next) => engine = next,
                        Err(exit) => return exit,
                    }
                }
            }
            Event::Engine(g, mut message) if g == generation => {
                if !peer.engine(&mut message) {
                    continue;
                }
                if message["type"] == "stop" {
                    peer.cancel_pending(&engine);
                }
                match forward_to_browser(output, message, &mut peer) {
                    Ok(Some(refusal)) => {
                        let _ = engine.send(refusal);
                    }
                    Ok(None) => {}
                    Err(exit) => return exit,
                }
            }
            Event::EngineEnd(g) if g == generation => {
                peer.reset_engine();
                match reconnect(output, port, policy, &mut generation, &tx) {
                    Ok(next) => engine = next,
                    Err(exit) => return exit,
                }
            }
            // Leftovers from a connection that was already replaced.
            Event::Engine(..) | Event::EngineEnd(_) => {}
            Event::BrowserEnd(None) => return HostExit::BrowserClosed,
            Event::BrowserEnd(Some(e)) => return HostExit::BadFrame(e),
        }
    }
    HostExit::BrowserClosed
}

fn status(engine: &str) -> Value {
    json!({"type": "status", "engine": engine})
}

#[derive(Default)]
struct Peer {
    hello: bool,
    parts: bool,
    delivery_metadata: bool,
    welcomed: bool,
    paired: bool,
    stopped: bool,
    stop_id: Option<String>,
    owner_link: Option<String>,
    awaiting_stop_state: bool,
    pair_code: Option<String>,
    // The extension echoes this delivery ID. Engine IDs may be reused on a later link.
    deliveries: HashMap<String, Delivery>,
    transfer: u32,
}

struct Delivery {
    engine_id: Id,
    retired: bool,
}

impl Peer {
    fn retire_pending(&mut self) {
        for delivery in self.deliveries.values_mut() {
            delivery.retired = true;
        }
    }

    fn reset_engine(&mut self) {
        self.hello = false;
        self.welcomed = false;
        self.paired = false;
        self.owner_link = None;
        self.pair_code = None;
        self.retire_pending();
    }

    fn cancel_pending(&mut self, engine: &Sender<Value>) {
        for delivery in self
            .deliveries
            .values_mut()
            .filter(|delivery| !delivery.retired)
        {
            delivery.retired = true;
            let _ = engine.send(refused(
                &json!(delivery.engine_id),
                "stopped_by_user",
                "browser control is stopped",
            ));
        }
    }

    fn browser(&mut self, msg: &mut Value) -> bool {
        match msg["type"].as_str() {
            Some("hello") => {
                self.reset_engine();
                let compatible = msg["proto"] == crate::PROTOCOL_VERSION;
                self.hello = compatible;
                if msg.get("stopped").is_some() && msg["stopped"] != false {
                    self.stopped = true;
                    self.stop_id = stop_id(msg);
                }
                if self.stopped {
                    msg["stopped"] = json!(true);
                }
                if let Some(fields) = msg.as_object_mut() {
                    fields.remove("stop_id");
                }
                self.parts = false;
                self.delivery_metadata = false;
                if let Some(caps) = msg.get_mut("capabilities").and_then(Value::as_array_mut) {
                    self.parts = compatible && caps.iter().any(|cap| cap == CAPABILITY);
                    self.delivery_metadata =
                        self.parts && caps.iter().any(|cap| cap == DELIVERY_CAPABILITY);
                    // Port framing is negotiated with the host, not the engine.
                    caps.retain(|cap| cap != CAPABILITY && cap != DELIVERY_CAPABILITY);
                    if caps.is_empty()
                        && let Some(obj) = msg.as_object_mut()
                    {
                        obj.remove("capabilities");
                    }
                }
            }
            Some("stop") => {
                self.stopped = true;
                self.stop_id = stop_id(msg);
                self.awaiting_stop_state = false;
                *msg = stop_frame(msg, "browser");
            }
            Some("stop_state") => {
                if self.awaiting_stop_state && self.current_link(msg) {
                    self.awaiting_stop_state = false;
                    self.stop_id = stop_id(msg);
                }
                return false;
            }
            Some("resume") => {
                if !self.stopped
                    || self.awaiting_stop_state
                    || !self.current_link(msg)
                    || msg["by"] != "owner"
                    || self.stop_id.is_none()
                    || self.stop_id != stop_id(msg)
                {
                    return false;
                }
                self.stopped = false;
                self.stop_id = None;
                *msg = json!({"type":"resume","by":"owner"});
            }
            Some("ping") => {}
            Some("pair_confirm") => {
                if self.pair_code.is_none() || self.pair_code.as_deref() != msg["code"].as_str() {
                    return false;
                }
                self.pair_code = None;
            }
            Some("res") => {
                let Some(wire_id) = msg["id"].as_str() else {
                    return false;
                };
                let Some(delivery) = self.deliveries.remove(wire_id) else {
                    return false;
                };
                if delivery.retired || self.stopped || !self.paired {
                    return false;
                }
                msg["id"] = json!(delivery.engine_id);
                return true;
            }
            Some("event") => return !self.stopped && self.paired,
            _ => return false,
        }
        true
    }

    fn current_link(&self, msg: &Value) -> bool {
        self.paired
            && self.owner_link.is_some()
            && self.owner_link.as_deref() == msg["owner_link"].as_str()
    }

    fn engine(&mut self, msg: &mut Value) -> bool {
        match msg["type"].as_str() {
            Some("welcome") => {
                if !self.hello {
                    return false;
                }
                self.retire_pending();
                self.pair_code = None;
                self.welcomed = msg["proto"] == crate::PROTOCOL_VERSION;
                self.paired = self.welcomed && msg["paired"] == true;
            }
            Some("paired") if self.welcomed => {
                self.pair_code = None;
                self.retire_pending();
                self.paired = true;
            }
            Some("pair") if self.welcomed => {
                self.retire_pending();
                self.paired = false;
                self.pair_code = msg["code"].as_str().map(str::to_owned);
            }
            Some("stop") => {
                self.stopped = true;
                self.stop_id = None;
                *msg = stop_frame(msg, "engine");
            }
            Some("resume" | "paired" | "pair" | "status" | "stop_state" | "stop_guard") => {
                return false;
            }
            Some("cmd" | "cmd_part" | "cmd_delivery" | "transport") => return true,
            _ => return self.paired && !self.stopped,
        }
        self.owner_link = self.paired.then(|| uuid::Uuid::new_v4().to_string());
        self.awaiting_stop_state = self.stopped && self.paired;
        if let Some(link) = &self.owner_link {
            msg["owner_link"] = json!(link);
        } else if let Some(fields) = msg.as_object_mut() {
            fields.remove("owner_link");
        }
        true
    }
}

// Stop itself must fit in a native frame even if the sender attached a large payload.
fn stop_frame(msg: &Value, fallback: &str) -> Value {
    let reason = msg["reason"]
        .as_str()
        .filter(|reason| reason.len() <= 128)
        .unwrap_or(fallback);
    json!({"type":"stop","scope":"all","reason":reason})
}

fn stop_id(msg: &Value) -> Option<String> {
    msg["stop_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 128)
        .map(str::to_owned)
}

fn message_id(msg: &Value) -> Option<Id> {
    serde::Deserialize::deserialize(&msg["id"]).ok()
}

fn refused(id: &Value, code: &str, reason: &str) -> Value {
    // The refusal goes straight back to the engine. Fragment-header limits only
    // apply on the browser port, so every valid command ID can be echoed intact.
    if id.is_string() || id.as_u64().is_some() {
        json!({"type":"res","id":id,"ok":false,"error":{"code":code,"message":reason}})
    } else {
        json!({"type":"error","code":code,"message":reason})
    }
}

/// Return a refusal to the engine when its command cannot reach the browser.
fn forward_to_browser<W: Write>(
    output: &mut W,
    message: Value,
    peer: &mut Peer,
) -> Result<Option<Value>, HostExit> {
    if matches!(
        message["type"].as_str(),
        Some("cmd_part" | "cmd_delivery" | "transport")
    ) {
        return Ok(Some(refused(
            &message["id"],
            "bad_request",
            "transport frames are reserved for the native host",
        )));
    }
    if message["type"] != "cmd" {
        return match write_frame(output, &message) {
            Ok(()) => Ok(None),
            Err(FrameError::TooLarge { len, limit }) => {
                let error = json!({"type":"error","code":"too_large","id":message.get("id"),"len":len,"limit":limit});
                write_frame(output, &error).map_err(HostExit::BrowserGone)?;
                Ok(None)
            }
            Err(error) => Err(HostExit::BrowserGone(error)),
        };
    }

    if peer.stopped {
        return Ok(Some(refused(
            &message["id"],
            "stopped_by_user",
            "browser control is stopped",
        )));
    }
    if !peer.paired {
        return Ok(Some(refused(
            &message["id"],
            "not_paired",
            "browser pairing is required",
        )));
    }
    let Some(id) = message_id(&message) else {
        return Ok(Some(refused(
            &message["id"],
            "bad_request",
            "missing command ID",
        )));
    };
    if peer.deliveries.len() >= 1024
        || peer
            .deliveries
            .values()
            .any(|delivery| delivery.engine_id == id)
    {
        return Ok(Some(refused(
            &message["id"],
            "bad_request",
            "too many pending commands or duplicate ID",
        )));
    }

    let wire_id = URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes());
    let refusal = if peer.delivery_metadata {
        write_delivery(output, &message, &wire_id, peer)?
    } else {
        write_legacy_command(output, message, &id, &wire_id, peer)?
    };
    if refusal.is_some() {
        return Ok(refusal);
    }
    peer.deliveries.insert(
        wire_id,
        Delivery {
            engine_id: id,
            retired: false,
        },
    );
    Ok(None)
}

fn write_delivery<W: Write>(
    output: &mut W,
    message: &Value,
    wire_id: &str,
    peer: &mut Peer,
) -> Result<Option<Value>, HostExit> {
    let Some(transfer) = peer.transfer.checked_add(1) else {
        return Ok(Some(transfer_exhausted(&message["id"])));
    };
    let (total, parts) = match split_delivery(message, transfer, wire_id) {
        Ok(parts) => parts,
        Err(error) => return Ok(Some(fragment_refusal(&message["id"], error))),
    };
    let metadata = json!({"type":"cmd_delivery","transfer":transfer,"id":wire_id,"total":total});
    write_frame(output, &metadata).map_err(HostExit::BrowserGone)?;
    peer.transfer = transfer;
    write_parts(output, parts)?;
    Ok(None)
}

fn write_legacy_command<W: Write>(
    output: &mut W,
    mut message: Value,
    id: &Id,
    wire_id: &str,
    peer: &mut Peer,
) -> Result<Option<Value>, HostExit> {
    // A long or escaped engine ID can make the original command larger than the
    // delivered one. It still has to satisfy the same transport limits.
    if let Id::Text(text) = id
        && (text.len() > wire_id.len() || text.bytes().any(|b| b < b' ' || b == b'"' || b == b'\\'))
    {
        match write_frame(&mut std::io::sink(), &message) {
            Err(FrameError::TooLarge { .. }) => {
                if !peer.parts {
                    return Ok(Some(legacy_refusal(&message["id"])));
                }
                let Some(transfer) = peer.transfer.checked_add(1) else {
                    return Ok(Some(transfer_exhausted(&message["id"])));
                };
                if let Err(error) = split_command(&message, transfer) {
                    return Ok(Some(fragment_refusal(&message["id"], error)));
                }
            }
            Err(error) => return Err(HostExit::BrowserGone(error)),
            Ok(()) => {}
        }
    }
    let source_id = std::mem::replace(&mut message["id"], Value::String(wire_id.to_owned()));
    match write_frame(output, &message) {
        Ok(()) => {}
        Err(FrameError::TooLarge { .. }) => {
            if !peer.parts {
                return Ok(Some(legacy_refusal(&source_id)));
            }
            if !id.fits_header() {
                return Ok(Some(fragment_refusal(&source_id, ChunkError::Invalid)));
            }
            let Some(transfer) = peer.transfer.checked_add(1) else {
                return Ok(Some(transfer_exhausted(&source_id)));
            };
            let parts = match split_command(&message, transfer) {
                Ok(parts) => parts,
                Err(error) => return Ok(Some(fragment_refusal(&source_id, error))),
            };
            peer.transfer = transfer;
            write_parts(output, parts)?;
        }
        Err(error) => return Err(HostExit::BrowserGone(error)),
    }
    Ok(None)
}

fn write_parts<W: Write>(
    output: &mut W,
    parts: impl Iterator<Item = Part>,
) -> Result<(), HostExit> {
    for part in parts {
        let frame = serde_json::to_value(part)
            .map_err(|e| HostExit::BrowserGone(FrameError::InvalidJson(e)))?;
        write_frame(output, &frame).map_err(HostExit::BrowserGone)?;
    }
    Ok(())
}

fn transfer_exhausted(id: &Value) -> Value {
    refused(
        id,
        "too_large",
        "reconnect the native port to start a new transfer sequence",
    )
}

fn legacy_refusal(id: &Value) -> Value {
    refused(id, "too_large", "extension did not advertise cmd_parts_v1")
}

fn fragment_refusal(id: &Value, error: ChunkError) -> Value {
    match error {
        ChunkError::Frame(FrameError::TooLarge { .. }) => {
            refused(id, "too_large", "command exceeds the assembled size limit")
        }
        _ => refused(id, "bad_request", "invalid command for fragmentation"),
    }
}

fn reconnect<W: Write>(
    output: &mut W,
    port: &mut dyn EnginePort,
    policy: &RetryPolicy,
    generation: &mut u64,
    tx: &Sender<Event>,
) -> Result<Sender<Value>, HostExit> {
    write_frame(output, &status("reconnecting")).map_err(HostExit::BrowserGone)?;
    let Some(channel) = connect_with_retry(port, policy) else {
        let _ = write_frame(output, &status("unavailable"));
        return Err(HostExit::EngineUnavailable);
    };
    *generation += 1;
    let engine = attach(channel, *generation, tx.clone());
    write_frame(output, &status("connected")).map_err(HostExit::BrowserGone)?;
    Ok(engine)
}

fn connect_with_retry(port: &mut dyn EnginePort, policy: &RetryPolicy) -> Option<EngineChannel> {
    for attempt in 0..policy.attempts.max(1) {
        if attempt > 0 {
            thread::sleep(policy.interval);
        }
        if let Ok(channel) = port.connect() {
            return Some(channel);
        }
    }
    None
}

fn attach(channel: EngineChannel, generation: u64, tx: Sender<Event>) -> Sender<Value> {
    let EngineChannel {
        to_engine,
        from_engine,
    } = channel;
    thread::spawn(move || {
        for message in from_engine.iter() {
            if tx.send(Event::Engine(generation, message)).is_err() {
                return;
            }
        }
        let _ = tx.send(Event::EngineEnd(generation));
    });
    to_engine
}

fn spawn_browser_reader<R: Read + Send + 'static>(mut input: R, tx: Sender<Event>) {
    thread::spawn(move || {
        loop {
            let event = match read_frame(&mut input, MAX_FROM_BROWSER) {
                Ok(Some(message)) => Event::Browser(message),
                Ok(None) => Event::BrowserEnd(None),
                Err(e) => Event::BrowserEnd(Some(e)),
            };
            let end = matches!(event, Event::BrowserEnd(_));
            if tx.send(event).is_err() || end {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{MAX_TO_BROWSER, encode_frame};
    use std::collections::VecDeque;
    use std::io::{self, Cursor};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    /// stdin the test feeds frame by frame; dropping the sender is EOF.
    struct PipeReader {
        rx: Receiver<Vec<u8>>,
        buf: Cursor<Vec<u8>>,
    }

    impl Read for PipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            loop {
                let n = self.buf.read(out)?;
                if n > 0 {
                    return Ok(n);
                }
                match self.rx.recv() {
                    Ok(chunk) => self.buf = Cursor::new(chunk),
                    Err(_) => return Ok(0),
                }
            }
        }
    }

    #[derive(Clone, Default)]
    struct SharedOut(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedOut {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl SharedOut {
        fn frames(&self) -> Vec<Value> {
            let bytes = self.0.lock().unwrap().clone();
            let mut cur = Cursor::new(bytes);
            let mut out = Vec::new();
            while let Some(v) = read_frame(&mut cur, usize::MAX).unwrap() {
                out.push(v);
            }
            out
        }

        fn wait_for(&self, pred: impl Fn(&[Value]) -> bool) -> Vec<Value> {
            let start = Instant::now();
            loop {
                let frames = self.frames();
                if pred(&frames) {
                    return frames;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "timed out: {frames:?}"
                );
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// The engine end of one connection, held by the test.
    struct EngineEnd {
        from_browser: Receiver<Value>,
        to_browser: Sender<Value>,
    }

    fn engine_pair() -> (EngineChannel, EngineEnd) {
        let (to_engine, from_browser) = mpsc::channel();
        let (to_browser, from_engine) = mpsc::channel();
        (
            EngineChannel {
                to_engine,
                from_engine,
            },
            EngineEnd {
                from_browser,
                to_browser,
            },
        )
    }

    /// Hands out prepared outcomes in order, then fails.
    struct ScriptedPort {
        outcomes: VecDeque<Option<EngineChannel>>,
        attempts: Arc<Mutex<u32>>,
    }

    impl EnginePort for ScriptedPort {
        fn connect(&mut self) -> Result<EngineChannel, PortError> {
            *self.attempts.lock().unwrap() += 1;
            self.outcomes
                .pop_front()
                .flatten()
                .ok_or_else(|| PortError::Unavailable("scripted".to_owned()))
        }
    }

    fn fast() -> RetryPolicy {
        RetryPolicy {
            attempts: 3,
            interval: Duration::from_millis(10),
        }
    }

    struct Harness {
        stdin: Option<Sender<Vec<u8>>>,
        out: SharedOut,
        attempts: Arc<Mutex<u32>>,
        done: thread::JoinHandle<HostExit>,
    }

    impl Harness {
        fn start(outcomes: Vec<Option<EngineChannel>>) -> Self {
            let (stdin, rx) = mpsc::channel();
            let out = SharedOut::default();
            let attempts = Arc::new(Mutex::new(0));
            let mut port = ScriptedPort {
                outcomes: outcomes.into(),
                attempts: attempts.clone(),
            };
            let mut writer = out.clone();
            let done = thread::spawn(move || {
                let input = PipeReader {
                    rx,
                    buf: Cursor::new(Vec::new()),
                };
                run(input, &mut writer, &mut port, &fast())
            });
            Self {
                stdin: Some(stdin),
                out,
                attempts,
                done,
            }
        }

        fn send(&self, message: Value) {
            let bytes = encode_frame(&message, usize::MAX).unwrap();
            self.stdin.as_ref().unwrap().send(bytes).unwrap();
        }

        fn close_stdin(&mut self) {
            self.stdin = None;
        }
    }

    fn recv(end: &EngineEnd) -> Value {
        end.from_browser
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
    }

    #[test]
    fn ping_is_answered_by_the_host_and_never_reaches_the_engine() {
        let (channel, end) = engine_pair();
        let mut h = Harness::start(vec![Some(channel)]);
        h.send(json!({"type": "ping", "id": 41}));
        let frames = h.out.wait_for(|f| f.len() >= 2);
        assert_eq!(frames[0], json!({"type": "status", "engine": "connected"}));
        assert_eq!(frames[1], json!({"type": "pong", "id": 41, "engine": true}));
        h.close_stdin();
        assert!(matches!(h.done.join().unwrap(), HostExit::BrowserClosed));
        assert!(
            end.from_browser.try_recv().is_err(),
            "ping leaked to the engine"
        );
    }

    #[test]
    fn messages_flow_both_ways() {
        let (channel, end) = engine_pair();
        let mut h = Harness::start(vec![Some(channel)]);
        let hello = json!({"type": "hello", "proto": 1, "browser": "chrome"});
        h.send(hello.clone());
        assert_eq!(recv(&end), hello);
        end.to_browser
            .send(json!({"type": "welcome", "proto": 1, "paired": false}))
            .unwrap();
        let frames = h.out.wait_for(|f| f.len() >= 2);
        assert_eq!(frames[1]["type"], "welcome");
        h.close_stdin();
        assert_eq!(h.done.join().unwrap().code(), EXIT_OK);
    }

    #[test]
    fn closing_stdin_ends_the_host_and_disconnects_the_engine() {
        let (channel, end) = engine_pair();
        let mut h = Harness::start(vec![Some(channel)]);
        h.out.wait_for(|f| !f.is_empty());
        h.close_stdin();
        assert!(matches!(h.done.join().unwrap(), HostExit::BrowserClosed));
        // The host dropped its sender: the engine sees the browser is gone.
        assert!(
            end.from_browser
                .recv_timeout(Duration::from_secs(5))
                .is_err()
        );
    }

    #[test]
    fn no_engine_exits_after_the_retry_window() {
        let h = Harness::start(vec![]);
        let exit = h.done.join().unwrap();
        assert_eq!(exit.code(), EXIT_ENGINE_UNAVAILABLE);
        assert_eq!(*h.attempts.lock().unwrap(), 3);
        assert_eq!(
            h.out.frames(),
            vec![json!({"type": "status", "engine": "unavailable"})]
        );
    }

    #[test]
    fn default_policy_gives_up_within_five_seconds() {
        let p = RetryPolicy::default();
        assert!(p.interval * (p.attempts - 1) < Duration::from_secs(5));
    }

    #[test]
    fn engine_restart_is_followed_by_reconnect() {
        let (first, first_end) = engine_pair();
        let (second, second_end) = engine_pair();
        // One failed attempt between the two connections.
        let mut h = Harness::start(vec![Some(first), None, Some(second)]);
        h.out.wait_for(|f| !f.is_empty());
        drop(first_end);
        let frames = h.out.wait_for(|f| f.len() >= 3);
        assert_eq!(
            frames[1],
            json!({"type": "status", "engine": "reconnecting"})
        );
        assert_eq!(frames[2], json!({"type": "status", "engine": "connected"}));
        h.send(json!({"type":"res","id":1,"ok":true}));
        h.send(json!({"type":"hello","proto":1}));
        assert_eq!(recv(&second_end), json!({"type":"hello","proto":1}));
        assert_eq!(*h.attempts.lock().unwrap(), 3);
        h.close_stdin();
        assert!(matches!(h.done.join().unwrap(), HostExit::BrowserClosed));
    }

    #[test]
    fn engine_lost_for_good_exits_with_unavailable() {
        let (first, first_end) = engine_pair();
        let h = Harness::start(vec![Some(first)]);
        h.out.wait_for(|f| !f.is_empty());
        drop(first_end);
        assert_eq!(h.done.join().unwrap().code(), EXIT_ENGINE_UNAVAILABLE);
        let frames = h.out.frames();
        assert_eq!(
            frames.last().unwrap(),
            &json!({"type": "status", "engine": "unavailable"})
        );
    }

    #[test]
    fn saved_stop_blocks_data_and_rejects_stale_or_unpaired_resume() {
        let (channel, end) = engine_pair();
        let mut h = Harness::start(vec![Some(channel)]);
        h.send(json!({"type":"hello","proto":1,"stopped":true,"stop_id":"first"}));
        assert_eq!(recv(&end)["stopped"], true);
        let welcome = json!({"type":"welcome","proto":1,"paired":true});
        end.to_browser.send(welcome.clone()).unwrap();
        end.to_browser.send(json!({"type":"resume"})).unwrap();
        let cmd = json!({"type":"cmd","id":21,"method":"navak.listTabs","session":"fixture"});
        end.to_browser.send(cmd.clone()).unwrap();
        assert_eq!(recv(&end)["error"]["code"], "stopped_by_user");
        let frames = h.out.frames();
        assert!(
            !frames
                .iter()
                .any(|f| f["type"] == "cmd" || f["type"] == "resume")
        );
        let link = frames.iter().find(|f| f["type"] == "welcome").unwrap()["owner_link"].clone();
        assert!(link.is_string());
        let resume = json!({"type":"resume","by":"owner","stop_id":"first","owner_link":link});
        h.send(json!({"type":"stop","scope":"all","reason":"popup","stop_id":"second"}));
        assert_eq!(recv(&end)["type"], "stop");
        h.send(resume.clone());
        h.send(json!({"type":"event","data":"private"}));
        h.send(json!({"type":"res","id":21,"ok":true,"result":"private"}));
        h.send(json!({"type":"hello","proto":1}));
        assert_eq!(recv(&end)["stopped"], true);
        let mut current = resume;
        current["stop_id"] = json!("second");
        h.send(current.clone());
        end.to_browser.send(welcome).unwrap();
        let frames = h
            .out
            .wait_for(|f| f.iter().filter(|v| v["type"] == "welcome").count() == 2);
        h.send(current.clone());
        current["owner_link"] = frames.last().unwrap()["owner_link"].clone();
        h.send(json!({"type":"stop_state","stop_id":"second","owner_link":current["owner_link"]}));
        h.send(current.clone());
        assert_eq!(recv(&end), json!({"type":"resume","by":"owner"}));
        h.send(current);
        h.send(json!({"type":"res","id":21,"ok":true,"result":"late"}));
        end.to_browser.send(cmd).unwrap();
        h.out
            .wait_for(|f| f.last().is_some_and(|v| v["type"] == "cmd"));
        h.send(json!({"type":"stop","reason":"popup","scope":"all"}));
        let replies = [recv(&end), recv(&end)];
        assert!(
            replies
                .iter()
                .any(|v| v["error"]["code"] == "stopped_by_user" && v["id"] == 21)
        );
        assert!(replies.iter().any(|v| v["type"] == "stop"));
        h.close_stdin();
        assert_eq!(h.done.join().unwrap().code(), EXIT_OK);
    }

    #[test]
    fn failed_resume_send_is_not_retried_on_replacement_engine() {
        let (first, old) = engine_pair();
        let (second, new) = engine_pair();
        let mut h = Harness::start(vec![Some(first), Some(second)]);
        h.send(json!({"type":"hello","proto":1,"stopped":true,"stop_id":"saved"}));
        assert_eq!(recv(&old)["type"], "hello");
        old.to_browser
            .send(json!({"type":"welcome","proto":1,"paired":true}))
            .unwrap();
        let frames = h
            .out
            .wait_for(|f| f.last().is_some_and(|v| v["type"] == "welcome"));
        let resume = json!({"type":"resume","by":"owner","stop_id":"saved","owner_link":frames.last().unwrap()["owner_link"]});
        // Keep the other half open so send failure, rather than EngineEnd, drives reconnect.
        drop(old.from_browser);
        h.send(json!({"type":"stop_state","stop_id":"saved","owner_link":resume["owner_link"]}));
        h.send(resume.clone());
        h.out
            .wait_for(|f| f.iter().filter(|v| v["engine"] == "connected").count() == 2);
        h.send(resume);
        h.send(json!({"type":"event","data":"old"}));
        h.send(json!({"type":"hello","proto":1,"stopped":false}));
        assert_eq!(recv(&new), json!({"type":"hello","proto":1,"stopped":true}));
        new.to_browser.send(json!({"type":"cmd","id":1})).unwrap();
        assert_eq!(recv(&new)["error"]["code"], "stopped_by_user");
        h.close_stdin();
        assert_eq!(h.done.join().unwrap().code(), EXIT_OK);
    }

    // A native extension treats the ID as opaque and echoes it unchanged.
    fn delivered_id(frame: &Value, command: &Value) -> Value {
        let wire = frame["id"].clone();
        let mut expected = command.clone();
        expected["id"] = wire.clone();
        assert_eq!(frame, &expected);
        assert_ne!(wire, command["id"]);
        assert!(message_id(frame).unwrap().fits_header());
        wire
    }

    #[test]
    fn engine_stop_cancels_in_flight_and_retires_its_result_across_resume() {
        let (channel, end) = engine_pair();
        let mut h = Harness::start(vec![Some(channel)]);
        h.send(json!({"type":"hello","proto":1}));
        assert_eq!(recv(&end)["type"], "hello");
        end.to_browser
            .send(json!({"type":"welcome","proto":1,"paired":true}))
            .unwrap();
        let cmd = json!({"type":"cmd","id":42,"session":"fixture","method":"navak.listTabs"});
        end.to_browser.send(cmd.clone()).unwrap();
        let frames = h
            .out
            .wait_for(|f| f.last().is_some_and(|v| v["type"] == "cmd"));
        let first = delivered_id(frames.last().unwrap(), &cmd);
        end.to_browser
            .send(json!({"type":"stop","scope":"all","reason":"x".repeat(MAX_TO_BROWSER)}))
            .unwrap();
        assert_eq!(recv(&end)["error"]["code"], "stopped_by_user");
        let frames = h
            .out
            .wait_for(|f| f.last().is_some_and(|v| v["type"] == "stop"));
        assert_eq!(frames.last().unwrap()["reason"], "engine");
        let link = &frames.last().unwrap()["owner_link"];
        h.send(json!({"type":"stop_state","stop_id":"new","owner_link":link}));
        h.send(json!({"type":"resume","by":"owner","stop_id":"new","owner_link":link}));
        assert_eq!(recv(&end), json!({"type":"resume","by":"owner"}));
        end.to_browser.send(cmd.clone()).unwrap();
        assert_eq!(recv(&end)["error"]["code"], "bad_request");
        h.send(json!({"type":"res","id":first,"ok":true,"result":"retired"}));
        h.send(json!({"type":"event","kind":"barrier"}));
        assert_eq!(recv(&end)["kind"], "barrier");
        end.to_browser.send(cmd.clone()).unwrap();
        let frames = h
            .out
            .wait_for(|f| f.iter().filter(|v| v["type"] == "cmd").count() == 2);
        let second = delivered_id(frames.last().unwrap(), &cmd);
        assert_ne!(second, first);
        h.send(json!({"type":"res","id":second,"ok":true,"result":"current"}));
        let result = recv(&end);
        assert_eq!(result["id"], cmd["id"]);
        assert_eq!(result["result"], "current");
        h.close_stdin();
        assert_eq!(h.done.join().unwrap().code(), EXIT_OK);
    }

    #[test]
    fn large_commands_require_a_capable_extension_and_a_paired_engine() {
        let (channel, end) = engine_pair();
        let mut h = Harness::start(vec![Some(channel)]);
        let cmd = json!({"type":"cmd","id":17,"session":"demo","method":"example","params":"x".repeat(MAX_TO_BROWSER)});
        h.send(json!({"type":"hello","proto":1,"browser":"chrome"}));
        assert_eq!(recv(&end)["type"], "hello");
        end.to_browser.send(cmd.clone()).unwrap();
        assert_eq!(recv(&end)["error"]["code"], "not_paired");
        end.to_browser
            .send(json!({"type":"welcome","proto":1,"paired":true}))
            .unwrap();
        end.to_browser.send(cmd.clone()).unwrap();
        assert_eq!(recv(&end)["error"]["code"], "too_large");
        assert!(
            !h.out
                .frames()
                .iter()
                .any(|frame| frame["type"] == "cmd_part")
        );
        h.send(json!({"type":"hello","proto":1,"capabilities":[CAPABILITY]}));
        let hello = recv(&end);
        assert!(hello.get("capabilities").is_none());
        h.out
            .wait_for(|frames| frames.iter().any(|f| f["type"] == "transport"));
        end.to_browser.send(cmd.clone()).unwrap();
        assert_eq!(recv(&end)["error"]["code"], "not_paired");
        end.to_browser
            .send(json!({"type":"welcome","proto":1,"paired":true}))
            .unwrap();
        end.to_browser.send(cmd.clone()).unwrap();
        // A marker after the command makes this independent of timing or the number of parts.
        end.to_browser.send(json!({"type":"end_marker"})).unwrap();
        let frames = h
            .out
            .wait_for(|frames| frames.last().is_some_and(|f| f["type"] == "end_marker"));
        let mut assembler = navak_browser_proto::chunks::Assembler::default();
        let mut recovered = None;
        for part in frames.into_iter().filter(|f| f["type"] == "cmd_part") {
            recovered = assembler
                .push(serde_json::from_value(part).unwrap())
                .unwrap();
        }
        let recovered =
            serde_json::to_value(navak_browser_proto::Message::Cmd(recovered.unwrap())).unwrap();
        delivered_id(&recovered, &cmd);
        h.send(json!({"type":"stop","scope":"all","reason":"popup"}));
        let cancelled = recv(&end);
        assert_eq!(cancelled["id"], 17);
        assert_eq!(cancelled["error"]["code"], "stopped_by_user");
        assert_eq!(recv(&end)["type"], "stop");
        end.to_browser
            .send(json!({"type":"resume","by":"owner"}))
            .unwrap();
        end.to_browser.send(json!({"type":"cmd","id":19})).unwrap();
        let small = recv(&end);
        assert_eq!(small["id"], 19);
        assert_eq!(small["error"]["code"], "stopped_by_user");
        end.to_browser.send(cmd).unwrap();
        assert_eq!(recv(&end)["error"]["code"], "stopped_by_user");
        h.close_stdin();
        assert_eq!(h.done.join().unwrap().code(), EXIT_OK);
    }

    #[test]
    fn response_on_the_replacement_link_keeps_its_engine_id() {
        let mut peer = Peer {
            paired: true,
            ..Peer::default()
        };
        let command =
            json!({"type":"cmd","id":"request","method":"navak.listTabs","session":"fixture"});
        let mut bytes = Vec::new();
        assert!(
            forward_to_browser(&mut bytes, command.clone(), &mut peer)
                .unwrap()
                .is_none()
        );
        let first = delivered_id(
            &read_frame(&mut bytes.as_slice(), MAX_TO_BROWSER)
                .unwrap()
                .unwrap(),
            &command,
        );
        peer.reset_engine();
        assert!(!peer.browser(&mut json!({"type":"res","id":first,"ok":true})));
        peer.paired = true;

        bytes.clear();
        assert!(
            forward_to_browser(&mut bytes, command.clone(), &mut peer)
                .unwrap()
                .is_none()
        );
        let second = delivered_id(
            &read_frame(&mut bytes.as_slice(), MAX_TO_BROWSER)
                .unwrap()
                .unwrap(),
            &command,
        );
        assert_ne!(second, first);
        assert!(!peer.browser(&mut json!({"type":"res","id":first,"ok":true})));
        let mut response = json!({"type":"res","id":second,"ok":false,"error":{"code":"fixture"}});
        assert!(peer.browser(&mut response));
        assert_eq!(response["id"], command["id"]);
        assert_eq!(response["error"]["code"], "fixture");
    }

    #[test]
    fn pending_and_retired_deliveries_share_the_limit() {
        let mut peer = Peer {
            paired: true,
            ..Peer::default()
        };
        let cmd = |id| json!({"type":"cmd","id":id,"method":"fixture","session":"test"});
        for id in 0..1024 {
            assert!(
                forward_to_browser(&mut std::io::sink(), cmd(id), &mut peer)
                    .unwrap()
                    .is_none()
            );
        }
        peer.reset_engine();
        peer.paired = true;
        let mut bytes = Vec::new();
        let refusal = forward_to_browser(&mut bytes, cmd(1024), &mut peer)
            .unwrap()
            .unwrap();
        assert_eq!(refusal["error"]["code"], "bad_request");
        assert_eq!(refusal["id"], 1024);
        assert!(bytes.is_empty());
        let wire = peer.deliveries.keys().next().unwrap().clone();
        assert!(!peer.browser(&mut json!({"type":"res","id":wire,"ok":true})));
        assert!(
            forward_to_browser(&mut bytes, cmd(1024), &mut peer)
                .unwrap()
                .is_none()
        );
        assert_eq!(peer.deliveries.len(), 1024);
    }

    #[test]
    fn negotiated_delivery_preserves_the_original_body_at_both_ceilings() {
        use base64::engine::general_purpose::STANDARD;
        use navak_browser_proto::chunks::{MAX_COMMAND, PART_BYTES};

        let mut peer = Peer::default();
        let mut hello =
            json!({"type":"hello","proto":1,"capabilities":[CAPABILITY,DELIVERY_CAPABILITY]});
        assert!(peer.browser(&mut hello));
        assert!(hello.get("capabilities").is_none());
        assert!(peer.parts && peer.delivery_metadata);
        assert!(peer.engine(&mut json!({"type":"welcome","proto":1,"paired":true})));
        let mut previous = 0;
        for total in [128, MAX_TO_BROWSER, MAX_COMMAND, MAX_COMMAND + 1] {
            let mut cmd =
                json!({"type":"cmd","id":1,"method":"navak.listTabs","session":"test","params":""});
            let overhead = serde_json::to_vec(&cmd).unwrap().len();
            cmd["params"] = Value::String("x".repeat(total - overhead));
            let original = serde_json::to_vec(&cmd).unwrap();
            let mut bytes = Vec::new();
            let refusal = forward_to_browser(&mut bytes, cmd, &mut peer).unwrap();
            if total > MAX_COMMAND {
                let refusal = refusal.unwrap();
                assert_eq!(refusal["id"], 1);
                assert_eq!(refusal["error"]["code"], "too_large");
                assert!(bytes.is_empty());
                continue;
            }
            assert!(refusal.is_none());
            let mut input = bytes.as_slice();
            let metadata = read_frame(&mut input, MAX_TO_BROWSER).unwrap().unwrap();
            assert_eq!(metadata["type"], "cmd_delivery");
            assert_eq!(metadata["total"], total);
            let transfer = metadata["transfer"].as_u64().unwrap();
            assert!(transfer > previous);
            previous = transfer;
            let mut rebuilt = Vec::new();
            for index in 0..total.div_ceil(PART_BYTES) {
                let frame = read_frame(&mut input, MAX_TO_BROWSER).unwrap().unwrap();
                assert_eq!(frame["type"], "cmd_part");
                assert_eq!(frame["id"], metadata["id"]);
                assert_eq!(frame["transfer"], transfer);
                assert_eq!(frame["index"], index);
                assert_eq!(frame["total"], total);
                rebuilt.extend(STANDARD.decode(frame["data"].as_str().unwrap()).unwrap());
            }
            assert!(input.is_empty());
            assert!(
                rebuilt == original,
                "reassembled JSON differs from the engine command"
            );
            let mut reply = json!({"type":"res","id":metadata["id"],"ok":true});
            assert!(peer.browser(&mut reply));
            assert_eq!(reply["id"], 1);
        }
    }

    #[test]
    fn metadata_requires_negotiation_and_cannot_come_from_the_engine() {
        let mut peer = Peer::default();
        for capabilities in [json!([DELIVERY_CAPABILITY]), json!([CAPABILITY]), json!([])] {
            assert!(
                peer.browser(&mut json!({"type":"hello","proto":1,"capabilities":capabilities}))
            );
            assert!(!peer.delivery_metadata);
        }
        let hello =
            json!({"type":"hello","proto":1,"capabilities":[CAPABILITY,DELIVERY_CAPABILITY]});
        let (channel, end) = engine_pair();
        let mut h = Harness::start(vec![Some(channel)]);
        h.send(hello);
        assert!(recv(&end).get("capabilities").is_none());
        let frames = h
            .out
            .wait_for(|f| f.iter().any(|m| m["capability"] == DELIVERY_CAPABILITY));
        assert!(frames.iter().any(|m| m["capability"] == CAPABILITY));
        end.to_browser
            .send(json!({"type":"cmd_delivery","id":"unused"}))
            .unwrap();
        let refusal = recv(&end);
        assert_eq!(refusal["error"]["code"], "bad_request");
        assert_eq!(refusal["id"], "unused");
        h.close_stdin();
        assert_eq!(h.done.join().unwrap().code(), EXIT_OK);
    }

    #[test]
    fn replacing_a_long_id_does_not_bypass_either_size_limit() {
        for (parts, limit) in [
            (false, MAX_TO_BROWSER),
            (true, navak_browser_proto::chunks::MAX_COMMAND),
        ] {
            let id = "x".repeat(120);
            let mut command =
                json!({"type":"cmd","id":id,"method":"fixture","session":"test","params":""});
            let overhead = serde_json::to_vec(&command).unwrap().len();
            command["params"] = Value::String("a".repeat(limit + 1 - overhead));
            let mut peer = Peer {
                parts,
                paired: true,
                ..Peer::default()
            };
            let mut browser = Vec::new();
            let refusal = forward_to_browser(&mut browser, command, &mut peer)
                .unwrap()
                .unwrap();
            assert_eq!(refusal["id"], id);
            assert_eq!(refusal["error"]["code"], "too_large");
            assert!(browser.is_empty());
            assert!(peer.deliveries.is_empty());
        }
    }

    #[test]
    fn ordinary_success_error_and_duplicate_keep_the_exact_engine_id() {
        let mut peer = Peer {
            paired: true,
            ..Peer::default()
        };
        for id in [json!(u64::MAX), json!(""), json!("request")] {
            for ok in [true, false] {
                let command = json!({"type":"cmd","id":id,"session":"test","method":"fixture"});
                let mut bytes = Vec::new();
                assert!(
                    forward_to_browser(&mut bytes, command.clone(), &mut peer)
                        .unwrap()
                        .is_none()
                );
                let duplicate = forward_to_browser(&mut Vec::new(), command.clone(), &mut peer)
                    .unwrap()
                    .unwrap();
                assert_eq!(duplicate["id"], id);
                assert_eq!(duplicate["error"]["code"], "bad_request");
                let frame = read_frame(&mut bytes.as_slice(), MAX_TO_BROWSER)
                    .unwrap()
                    .unwrap();
                let wire = delivered_id(&frame, &command);
                let mut result = json!({"type":"res","id":wire,"ok":ok});
                assert!(peer.browser(&mut result));
                assert_eq!(result, json!({"type":"res","id":id,"ok":ok}));
            }
            let cmd = json!({"type":"cmd","id":id,"session":"test","method":"fixture"});
            let mut bytes = Vec::new();
            assert!(
                forward_to_browser(&mut bytes, cmd, &mut peer)
                    .unwrap()
                    .is_none()
            );
            let (tx, rx) = mpsc::channel();
            peer.cancel_pending(&tx);
            let cancelled = rx.try_recv().unwrap();
            assert_eq!(cancelled["id"], id);
            assert_eq!(cancelled["error"]["code"], "stopped_by_user");
        }
    }

    #[test]
    fn engine_refusals_echo_valid_ids_even_when_they_do_not_fit_a_fragment_header() {
        let mut peer = Peer {
            parts: true,
            welcomed: true,
            paired: true,
            ..Peer::default()
        };
        let mut browser = Vec::new();
        let mut command = json!({"type":"cmd","id":"я".repeat(65),"session":"session","method":"example","params":"x".repeat(MAX_TO_BROWSER)});
        let response = forward_to_browser(&mut browser, command.clone(), &mut peer)
            .unwrap()
            .unwrap();
        assert_eq!(response["id"], command["id"]);
        assert_eq!(response["error"]["code"], "bad_request");
        assert!(browser.is_empty());
        assert!(matches!(
            serde_json::from_value::<navak_browser_proto::Message>(response),
            Ok(navak_browser_proto::Message::Res { ok: false, .. })
        ));
        for id in [json!(0), json!(u64::MAX), json!("request"), json!("")] {
            command["id"] = id.clone();
            let response = refused(&command["id"], "too_large", "older extension");
            assert_eq!(response["type"], "res");
            assert_eq!(response["id"], id);
        }
        for id in [Value::Null, json!(-2), json!(1.5), json!({})] {
            command["id"] = id;
            let response = refused(&command["id"], "bad_request", "invalid command");
            assert_eq!(response["type"], "error");
            assert!(response.get("id").is_none());
        }
    }

    #[test]
    fn oversized_engine_message_becomes_an_error_and_the_host_keeps_going() {
        let (channel, end) = engine_pair();
        let mut h = Harness::start(vec![Some(channel)]);
        h.send(json!({"type":"hello","proto":1}));
        assert_eq!(recv(&end)["type"], "hello");
        end.to_browser
            .send(json!({"type":"welcome","proto":1,"paired":true}))
            .unwrap();
        let big = json!({"type": "res", "id": 9, "data": "z".repeat(MAX_TO_BROWSER)});
        end.to_browser.send(big).unwrap();
        end.to_browser
            .send(json!({"type": "res", "id": 10}))
            .unwrap();
        let frames = h.out.wait_for(|f| f.len() >= 4);
        assert_eq!(frames[2]["type"], "error");
        assert_eq!(frames[2]["code"], "too_large");
        assert_eq!(frames[2]["id"], 9);
        assert_eq!(frames[3], json!({"type": "res", "id": 10}));
        h.close_stdin();
        assert!(matches!(h.done.join().unwrap(), HostExit::BrowserClosed));
    }

    #[test]
    fn unreadable_browser_frame_ends_the_host() {
        let (channel, _end) = engine_pair();
        let h = Harness::start(vec![Some(channel)]);
        let mut bad = ((MAX_FROM_BROWSER + 1) as u32).to_le_bytes().to_vec();
        bad.extend_from_slice(b"{}");
        h.stdin.as_ref().unwrap().send(bad).unwrap();
        let exit = h.done.join().unwrap();
        assert!(matches!(
            exit,
            HostExit::BadFrame(FrameError::TooLarge { .. })
        ));
        assert_eq!(exit.code(), EXIT_BAD_FRAME);
    }

    #[test]
    fn no_engine_port_never_connects() {
        assert!(NoEngine.connect().is_err());
    }
}

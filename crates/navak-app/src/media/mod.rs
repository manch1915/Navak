//! Pictures in the feed: what the user attached to a message and what a
//! tool returned, as thumbnails, and one picture large on request.
//!
//! Events carry pictures by reference ([`ImageRef`]: id, type, size in
//! bytes and pixels). A picture is asked of the engine (`sessions.image`)
//! only for rows the list drew last frame, one request at a time; a viewer
//! asking for the same picture shares it. The engine answers with a file on
//! its disk (protocol 1.10), read as it decodes ([`file`]), or with the
//! bytes in base64 (an older engine). A file gone by the time it is read is
//! asked for once more, then the picture shows as missing. They are decoded
//! and scaled down on a background thread, one decode at a time in the
//! window, without the full raster of a large picture ([`decode`]); only
//! the scaled copy is kept, as BGRA. The copies of all thumbnails together
//! stay under [`MEMORY_LIMIT`]: past it, the ones shown longest ago go
//! first, and the window drops their textures too. A thumbnail's size comes
//! from the reference's pixels, so the row has its height before the bytes
//! arrive and does not jump when they do; drawn at another scale (the
//! window moved to another screen), it is decoded again while the old copy
//! paints.
//!
//! Every request and decode carries a ticket: a result whose ticket is no
//! longer the picture's (the view closed and opened again, the session
//! changed) is dropped before it touches anything. Records of pictures that
//! left the screen are forgotten after [`FORGET_AFTER_FRAMES`].
//!
//! The large view fetches the picture again, scales it to the window's size
//! and lets it go when closed.
//!
//! The copies are handed to GPUI as a ready `RenderImage`, so `img()`
//! neither decodes nor caches anything of its own (`ImageSource::Render`
//! goes straight to the sprite atlas; GPUI's asset cache only holds images
//! loaded from paths, addresses or `Image` bytes).

pub mod decode;
pub mod file;
pub mod view;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base64::Engine as _;
use gpui_kit::{App, EntityId, RenderImage};
use navak_core::event::ImageRef;

pub use decode::{Decoded, scale_bytes, scale_reader};
pub use file::{FileFailure, ImageStores, scale_file};

/// Largest thumbnail, in logical pixels: width and height.
pub const THUMB_MAX: (f32, f32) = (320., 240.);
/// The box of a picture whose size the reference does not give.
pub const THUMB_UNKNOWN: (f32, f32) = (160., 120.);
/// Decoded thumbnails kept at most, in bytes of pixels: thirteen at
/// 320×240, more than a screen shows; the ones on screen always stay. Each
/// copy also takes room in GPUI's texture pages, which never shrink, so a
/// small set that is fetched again when scrolled back to costs less than a
/// large one kept (measured with `scripts/feed-bench.ps1 -Media`).
pub const MEMORY_LIMIT: usize = 4 << 20;
/// Longest side of the large view when the window's size is unknown, in
/// physical pixels.
pub const VIEWER_MAX_SIDE: u32 = 1920;
/// Frames after which a picture off screen that holds no copy is
/// forgotten: it is asked for again if it comes back.
pub const FORGET_AFTER_FRAMES: u64 = 120;

/// The size a thumbnail of a `width`×`height` picture is drawn at: within
/// [`THUMB_MAX`], proportions kept, never larger than the picture.
pub fn thumb_size(width: Option<u32>, height: Option<u32>) -> (f32, f32) {
    match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            let (w, h) = (w as f32, h as f32);
            let scale = (THUMB_MAX.0 / w).min(THUMB_MAX.1 / h).min(1.);
            ((w * scale).round().max(1.), (h * scale).round().max(1.))
        }
        _ => THUMB_UNKNOWN,
    }
}

/// Why a picture is not shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFailure {
    /// Larger than the engine sends (`too_large`) or than the window
    /// decodes.
    TooLarge,
    /// The engine no longer has it (`not_found`).
    Missing,
    /// Not PNG, JPEG, GIF or WebP.
    Unsupported,
    /// The bytes do not decode.
    Broken,
    /// Anything else: the connection, an old engine.
    Failed,
}

/// Decodes base64 `data` and scales the picture to fit `max_w`×`max_h`
/// physical pixels, keeping its proportions; a smaller picture keeps its
/// size. Only PNG, JPEG, GIF (its first frame) and WebP are decoded.
pub fn decode_scaled(data: &str, max_w: u32, max_h: u32) -> Result<Decoded, ImageFailure> {
    scale_bytes(&from_base64(data)?, max_w, max_h)
}

/// The bytes of base64 `data`.
pub fn from_base64(data: &str) -> Result<Vec<u8>, ImageFailure> {
    base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|_| ImageFailure::Broken)
}

/// The bytes of base64 `data`, decoded inside the text's own buffer: a
/// 5 MB picture arrives as 6.7 MB of text, and a second buffer for its
/// bytes would hold both at once.
pub fn from_base64_in_place(data: String) -> Result<Vec<u8>, ImageFailure> {
    const CHUNK: usize = 64 << 10;
    let mut buffer = data.into_bytes();
    let mut scratch = [0u8; CHUNK / 4 * 3];
    let (mut read, mut written) = (0, 0);
    while read < buffer.len() {
        let end = (read + CHUNK).min(buffer.len());
        let n = base64::engine::general_purpose::STANDARD
            .decode_slice(&buffer[read..end], &mut scratch)
            .map_err(|_| ImageFailure::Broken)?;
        // What is written never passes what was read: three bytes out for
        // four in.
        buffer[written..written + n].copy_from_slice(&scratch[..n]);
        written += n;
        read = end;
    }
    buffer.truncate(written);
    Ok(buffer)
}

/// Turns a decoded copy into an image GPUI paints as is.
pub fn render_image(decoded: Decoded) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(decoded.width, decoded.height, decoded.bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// What a thumbnail shows now.
#[derive(Clone, Debug)]
pub enum Thumb {
    /// Waiting for its bytes or its decoding.
    Loading,
    /// Ready.
    Ready(Arc<RenderImage>),
    /// Not shown, and why.
    Failed(ImageFailure),
}

#[derive(Debug)]
enum State {
    /// Drawn, not asked for yet.
    Wanted,
    /// Asked for; the bytes are on the way.
    Asked,
    /// Being decoded.
    Decoding,
    Ready {
        image: Arc<RenderImage>,
        bytes: usize,
        /// The size it was decoded to.
        target: (u32, u32),
    },
    Failed(ImageFailure),
}

#[derive(Debug)]
struct Held {
    state: State,
    /// The frame that last drew it.
    shown: u64,
    /// Physical size the copy is to be decoded to.
    target: (u32, u32),
    /// The request or decode under way for it, if any.
    ticket: Option<u64>,
}

impl Held {
    /// A ready copy decoded for another scale than the one drawn now.
    fn stale(&self) -> bool {
        match self.state {
            State::Ready { target, .. } => {
                let off = |a: u32, b: u32| a.abs_diff(b) * 10 > b.max(1);
                self.ticket.is_none()
                    && (off(target.0, self.target.0) || off(target.1, self.target.1))
            }
            _ => false,
        }
    }

    fn busy(&self) -> bool {
        self.ticket.is_some()
    }
}

/// What the large view shows.
#[derive(Clone, Debug)]
pub struct Viewer {
    /// The picture.
    pub image: ImageRef,
    /// Its copy, once decoded.
    pub state: Thumb,
    /// Physical size to decode it to.
    pub target: (u32, u32),
    ticket: u64,
}

/// What to do with bytes that arrived: decode them for a thumbnail, for
/// the large view, or both; each with the ticket its result must carry.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Decode {
    /// Decode a thumbnail of this physical size.
    pub thumb: Option<((u32, u32), u64)>,
    /// Decode for the large view at this size.
    pub viewer: Option<((u32, u32), u64)>,
}

/// See the module documentation.
#[derive(Debug)]
pub struct MediaStore {
    held: HashMap<String, Held>,
    /// Pictures whose bytes were asked for and have not come.
    fetching: HashSet<String>,
    frame: u64,
    next_ticket: u64,
    bytes: usize,
    limit: usize,
    viewer: Option<Viewer>,
    /// Images no longer held whose textures the window should drop.
    released: Vec<Arc<RenderImage>>,
    /// Pictures whose file was gone once and that were asked for again:
    /// a second loss ends in [`ImageFailure::Missing`].
    retried: HashSet<String>,
    /// Pictures to ask for again now, ahead of anything else.
    reask: Vec<String>,
    asked: u64,
    decoded: u64,
    evicted: u64,
}

impl Default for MediaStore {
    fn default() -> Self {
        Self::with_limit(MEMORY_LIMIT)
    }
}

impl MediaStore {
    /// A store that keeps at most `limit` bytes of thumbnails.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            held: HashMap::new(),
            fetching: HashSet::new(),
            frame: 0,
            next_ticket: 0,
            bytes: 0,
            limit,
            viewer: None,
            released: Vec::new(),
            retried: HashSet::new(),
            reask: Vec::new(),
            asked: 0,
            decoded: 0,
            evicted: 0,
        }
    }

    fn ticket(&mut self) -> u64 {
        self.next_ticket += 1;
        self.next_ticket
    }

    /// A new frame starts drawing. Now and then, records of pictures long
    /// off screen that hold no copy are forgotten.
    pub fn next_frame(&mut self) {
        self.frame += 1;
        if self.frame.is_multiple_of(32) {
            let frame = self.frame;
            self.held.retain(|_, held| {
                held.busy()
                    || matches!(held.state, State::Ready { .. })
                    || held.shown + FORGET_AFTER_FRAMES >= frame
            });
            if self.held.capacity() > 4 * self.held.len().max(64) {
                self.held.shrink_to_fit();
            }
        }
    }

    /// The thumbnail of `image`, drawn this frame at `target` physical
    /// pixels.
    pub fn observe(&mut self, image: &ImageRef, target: (u32, u32)) -> Thumb {
        let frame = self.frame;
        let held = self.held.entry(image.id.clone()).or_insert(Held {
            state: State::Wanted,
            shown: frame,
            target,
            ticket: None,
        });
        held.shown = frame;
        held.target = target;
        // A picture the engine has no bytes of fails at once.
        if image.bytes == 0 && matches!(held.state, State::Wanted) {
            held.state = State::Failed(ImageFailure::Missing);
        }
        match &held.state {
            State::Wanted | State::Asked | State::Decoding => Thumb::Loading,
            State::Ready { image, .. } => Thumb::Ready(image.clone()),
            State::Failed(why) => Thumb::Failed(*why),
        }
    }

    fn busy(&self) -> bool {
        self.held.values().any(Held::busy)
    }

    /// Whether a picture drawn this frame waits to be asked for and nothing
    /// is on the way: the next frame would ask for it.
    pub fn wants_frame(&self) -> bool {
        let frame = self.frame;
        !self.reask.is_empty()
            || !self.busy()
                && self.held.values().any(|held| {
                    held.shown == frame && (matches!(held.state, State::Wanted) || held.stale())
                })
    }

    /// The picture to ask the engine for now: drawn in the last frame and
    /// not asked for (or held at another scale), while nothing else is on
    /// the way; `None` also when its bytes are already coming for the
    /// large view.
    pub fn to_ask(&mut self) -> Option<String> {
        // A picture whose file was gone keeps its work waiting: it goes
        // first, and is the request on the way.
        if let Some(id) = self.reask.pop() {
            self.asked += 1;
            return Some(id);
        }
        if self.busy() {
            return None;
        }
        let frame = self.frame;
        let id = self
            .held
            .iter()
            .find(|(_, held)| {
                held.shown == frame && (matches!(held.state, State::Wanted) || held.stale())
            })
            .map(|(id, _)| id.clone())?;
        let ticket = self.ticket();
        if let Some(held) = self.held.get_mut(&id) {
            held.ticket = Some(ticket);
            if matches!(held.state, State::Wanted) {
                held.state = State::Asked;
            }
        }
        self.asked += 1;
        // Coming already for the large view: it serves both.
        self.fetching.insert(id.clone()).then_some(id)
    }

    /// The bytes of `id` arrived: what to decode. A thumbnail no longer on
    /// screen goes back to waiting, without decoding, and is asked for
    /// again when it is drawn.
    pub fn arrived(&mut self, id: &str) -> Decode {
        self.fetching.remove(id);
        let frame = self.frame;
        let viewer = self
            .viewer
            .as_ref()
            .filter(|v| v.image.id == id && matches!(v.state, Thumb::Loading))
            .map(|v| (v.target, v.ticket));
        let mut thumb = None;
        if let Some(held) = self.held.get_mut(id)
            && let Some(ticket) = held.ticket
            && !matches!(held.state, State::Decoding)
        {
            if frame.saturating_sub(held.shown) <= 1 {
                if matches!(held.state, State::Asked) {
                    held.state = State::Decoding;
                }
                thumb = Some((held.target, ticket));
            } else {
                held.ticket = None;
                if matches!(held.state, State::Asked) {
                    held.state = State::Wanted;
                }
            }
        }
        Decode { thumb, viewer }
    }

    /// Whether a decode with `ticket` for `id` is still wanted: one whose
    /// picture left or was asked for anew is skipped before it starts.
    pub fn still_wanted(&self, id: &str, ticket: u64) -> bool {
        self.held
            .get(id)
            .is_some_and(|held| held.ticket == Some(ticket))
            || self
                .viewer
                .as_ref()
                .is_some_and(|v| v.image.id == id && v.ticket == ticket)
    }

    /// Asking for or decoding `id` failed; `ticket` is the work's, `None`
    /// for a refusal of the engine, which ends whatever waits for `id`.
    pub fn failed(&mut self, id: &str, ticket: Option<u64>, why: ImageFailure) {
        if ticket.is_none() {
            self.fetching.remove(id);
        }
        let matches = |own: Option<u64>| ticket.is_none() || own == ticket;
        if let Some(held) = self.held.get_mut(id)
            && held.ticket.is_some()
            && matches(held.ticket)
        {
            held.ticket = None;
            // A refresh that failed keeps the copy it had.
            if !matches!(held.state, State::Ready { .. }) {
                held.state = State::Failed(why);
            }
        }
        if let Some(viewer) = self.viewer.as_mut()
            && viewer.image.id == id
            && matches!(viewer.state, Thumb::Loading)
            && matches(Some(viewer.ticket))
        {
            viewer.state = Thumb::Failed(why);
        }
    }

    /// The file of `id` was gone when read for the work of `tickets`.
    /// The first time, the work waits and the picture is asked for again
    /// (returns `true`); the second time, or when no work wants it any
    /// more, `false`: the caller ends the work.
    pub fn file_gone(&mut self, id: &str, tickets: &[u64]) -> bool {
        if !tickets.iter().any(|ticket| self.still_wanted(id, *ticket)) {
            return false;
        }
        if self.retried.remove(id) {
            return false;
        }
        self.retried.insert(id.to_owned());
        if let Some(held) = self.held.get_mut(id)
            && matches!(held.state, State::Decoding)
        {
            // So the answer is decoded again when it comes.
            held.state = State::Asked;
        }
        self.fetching.insert(id.to_owned());
        self.reask.push(id.to_owned());
        true
    }

    /// The file of `id` was there: a later loss may be asked for again.
    pub fn file_found(&mut self, id: &str) {
        self.retried.remove(id);
    }

    /// The thumbnail of `id` decoded with `ticket`: keep it and let the
    /// ones shown longest ago go while over the limit. A copy for a ticket
    /// that is no longer the picture's is dropped.
    pub fn decoded(&mut self, id: &str, ticket: u64, image: Arc<RenderImage>, bytes: usize) {
        self.decoded += 1;
        let Some(held) = self
            .held
            .get_mut(id)
            .filter(|held| held.ticket == Some(ticket))
        else {
            self.released.push(image);
            return;
        };
        held.ticket = None;
        let target = held.target;
        let old = std::mem::replace(
            &mut held.state,
            State::Ready {
                image,
                bytes,
                target,
            },
        );
        if let State::Ready {
            image: old,
            bytes: old_bytes,
            ..
        } = old
        {
            self.bytes -= old_bytes;
            self.released.push(old);
        }
        self.bytes += bytes;
        self.evict(Some(id));
    }

    /// Drops thumbnails shown longest ago until the rest fit the limit;
    /// `keep` and the ones drawn this frame stay.
    fn evict(&mut self, keep: Option<&str>) {
        while self.bytes > self.limit {
            let frame = self.frame;
            let oldest = self
                .held
                .iter()
                .filter(|(id, held)| {
                    matches!(held.state, State::Ready { .. })
                        && !held.busy()
                        && held.shown < frame
                        && Some(id.as_str()) != keep
                })
                .min_by_key(|(_, held)| held.shown)
                .map(|(id, _)| id.clone());
            let Some(oldest) = oldest else {
                break;
            };
            if let Some(held) = self.held.remove(&oldest)
                && let State::Ready { image, bytes, .. } = held.state
            {
                self.bytes -= bytes;
                self.released.push(image);
                self.evicted += 1;
            }
        }
    }

    /// Opens the large view of `image` at `target` physical pixels; returns
    /// whether its bytes are to be asked for (not when they are on the way
    /// already).
    pub fn open(&mut self, image: ImageRef, target: (u32, u32)) -> bool {
        self.close();
        let ticket = self.ticket();
        let state = if image.bytes == 0 {
            Thumb::Failed(ImageFailure::Missing)
        } else {
            Thumb::Loading
        };
        let ask = matches!(state, Thumb::Loading) && self.fetching.insert(image.id.clone());
        self.viewer = Some(Viewer {
            image,
            state,
            target,
            ticket,
        });
        ask
    }

    /// The large view's copy decoded with `ticket`; dropped unless the view
    /// is still the one that asked.
    pub fn viewer_decoded(&mut self, id: &str, ticket: u64, image: Arc<RenderImage>) {
        match self.viewer.as_mut() {
            Some(viewer)
                if viewer.image.id == id
                    && viewer.ticket == ticket
                    && matches!(viewer.state, Thumb::Loading) =>
            {
                viewer.state = Thumb::Ready(image);
            }
            _ => self.released.push(image),
        }
    }

    /// Closes the large view and lets its copy go.
    pub fn close(&mut self) {
        if let Some(Viewer {
            state: Thumb::Ready(image),
            ..
        }) = self.viewer.take()
        {
            self.released.push(image);
        }
    }

    /// The large view, when open.
    pub fn viewer(&self) -> Option<&Viewer> {
        self.viewer.as_ref()
    }

    /// Images whose textures the window should drop now.
    pub fn take_released(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.released)
    }

    /// Drops everything: another session. Work under way finds its ticket
    /// gone and lands nowhere.
    pub fn clear(&mut self) {
        self.close();
        for (_, held) in std::mem::take(&mut self.held) {
            if let State::Ready { image, .. } = held.state {
                self.released.push(image);
            }
        }
        self.fetching = HashSet::new();
        self.retried = HashSet::new();
        self.reask = Vec::new();
        self.bytes = 0;
    }

    /// The request on the way was lost: ask for its picture again.
    pub fn ask_again(&mut self) {
        self.fetching.clear();
        self.reask.clear();
        for held in self.held.values_mut() {
            if matches!(held.state, State::Asked) {
                held.state = State::Wanted;
                held.ticket = None;
            }
        }
    }

    /// Bytes of thumbnails held.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The most bytes of thumbnails kept from now on: the window shares one
    /// limit among the feeds it shows. Over the new limit, the ones shown
    /// longest ago go at once; those drawn this frame stay.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.evict(None);
    }

    /// The most bytes of thumbnails kept.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Pictures the store keeps a record of.
    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    /// Pictures asked for, decoded and let go so far: for measurements.
    pub fn counters(&self) -> (u64, u64, u64) {
        (self.asked, self.decoded, self.evicted)
    }
}

/// One picture is decoded at a time in the window: two large decodes at
/// once would double the moment's memory.
static DECODE_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// How a picture that arrived is to be read.
#[derive(Debug)]
pub enum Source {
    /// A file on the engine's disk, `bytes` long.
    File {
        /// Where it lies, as the engine said.
        path: PathBuf,
        /// Its size, as the engine said.
        bytes: u64,
        /// The session it was asked for: only that session's folders of
        /// the stores are read.
        session: String,
    },
    /// The bytes in base64.
    Base64(String),
}

/// What the decodes of one arrival read: shared by a thumbnail and the
/// large view of the same picture.
#[derive(Clone)]
enum Input {
    Bytes(Arc<Vec<u8>>),
    File(Arc<PathBuf>, u64, Arc<str>),
}

/// The store shared by the rows that draw pictures and the tasks that
/// decode them, and the view to redraw when one is ready.
#[derive(Clone)]
pub struct MediaShared {
    store: Arc<Mutex<MediaStore>>,
    view: EntityId,
}

impl MediaShared {
    /// A store for the pictures of view `view`.
    pub fn new(view: EntityId) -> Self {
        Self {
            store: Arc::default(),
            view,
        }
    }

    /// The store, locked. Nothing panics while holding it, but a poisoned
    /// lock still holds usable data.
    pub fn lock(&self) -> MutexGuard<'_, MediaStore> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Decodes the picture `id` that arrived, off the interface thread, as
    /// the store asks.
    pub fn arrived(&self, id: String, source: Source, cx: &mut App) {
        let decode = self.lock().arrived(&id);
        let work: Vec<(bool, (u32, u32), u64)> = decode
            .thumb
            .map(|(target, ticket)| (false, target, ticket))
            .into_iter()
            .chain(decode.viewer.map(|(target, ticket)| (true, target, ticket)))
            .collect();
        if work.is_empty() {
            return;
        }
        let store = self.store.clone();
        let view = self.view;
        let executor = cx.background_executor().clone();
        cx.spawn(async move |cx| {
            let lock = || store.lock().unwrap_or_else(PoisonError::into_inner);
            let input = match source {
                Source::File {
                    path,
                    bytes,
                    session,
                } => Input::File(Arc::new(path), bytes, session.into()),
                Source::Base64(data) => {
                    let permit = DECODE_GATE.acquire().await;
                    // The text goes as soon as it is bytes, before any
                    // decoding: a 5 MB picture is 6.7 MB of base64.
                    let bytes = executor
                        .spawn(async move { from_base64_in_place(data) })
                        .await;
                    drop(permit);
                    match bytes {
                        Ok(bytes) => Input::Bytes(Arc::new(bytes)),
                        Err(why) => {
                            let mut store = lock();
                            for (_, _, ticket) in &work {
                                store.failed(&id, Some(*ticket), why);
                            }
                            drop(store);
                            cx.update(|cx| cx.notify(view));
                            return;
                        }
                    }
                }
            };
            let mut gone = Vec::new();
            for (viewer, (w, h), ticket) in work {
                let permit = DECODE_GATE.acquire().await;
                if !lock().still_wanted(&id, ticket) {
                    continue;
                }
                let from_file = matches!(input, Input::File(..));
                let input = input.clone();
                let result = executor
                    .spawn(async move {
                        match input {
                            Input::Bytes(bytes) => {
                                scale_bytes(&bytes, w, h).map_err(FileFailure::from)
                            }
                            Input::File(path, bytes, session) => match file::image_stores() {
                                Some(stores) => scale_file(&path, bytes, stores, &session, w, h),
                                // Without its own idea of where the stores
                                // are, the window reads no file at all.
                                None => Err(FileFailure::Picture(ImageFailure::Failed)),
                            },
                        }
                    })
                    .await;
                drop(permit);
                let mut store = lock();
                if from_file && !matches!(result, Err(FileFailure::Gone)) {
                    store.file_found(&id);
                }
                match result.map(|decoded| (decoded.bgra.len(), render_image(decoded))) {
                    Ok((size, Some(image))) => {
                        if viewer {
                            store.viewer_decoded(&id, ticket, image);
                        } else {
                            store.decoded(&id, ticket, image, size);
                        }
                    }
                    Ok((_, None)) => store.failed(&id, Some(ticket), ImageFailure::Broken),
                    Err(FileFailure::Gone) => gone.push(ticket),
                    Err(FileFailure::Picture(why)) => store.failed(&id, Some(ticket), why),
                }
                drop(store);
                cx.update(|cx| cx.notify(view));
            }
            if !gone.is_empty() {
                let mut store = lock();
                if !store.file_gone(&id, &gone) {
                    for ticket in gone {
                        store.failed(&id, Some(ticket), ImageFailure::Missing);
                    }
                }
                drop(store);
                // The next frame asks for it again, or shows it missing.
                cx.update(|cx| cx.notify(view));
            }
        })
        .detach();
    }

    /// Runs `change` on the store and redraws the view.
    pub fn change<R>(&self, change: impl FnOnce(&mut MediaStore) -> R, cx: &mut App) -> R {
        let result = change(&mut self.lock());
        cx.notify(self.view);
        result
    }
}

#[cfg(test)]
mod tests;

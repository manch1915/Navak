//! Pictures of the feed decoded into files, so a local client reads them
//! from disk instead of receiving megabytes of base64 through the pipe.
//!
//! Layout: `<root>/<session id>/<generated name>.<ext>`. Names are random and
//! the extension comes from a fixed table, so nothing from a transcript or a
//! request ever becomes part of a path. The index lives in memory only: the
//! whole cache is emptied when the engine starts, which also removes what an
//! engine that did not stop cleanly left behind.
//!
//! A file is written under a temporary name and renamed when complete, so a
//! client never sees half a picture. One picture is decoded at a time (see
//! [`FeedImageCache::work`]): the engine never holds two pictures' worth of
//! memory for this. The cache is bounded by total bytes and file count; the
//! least recently asked for pictures go first. A session's pictures go when
//! the session is deleted.
//!
//! Every directory below the root must be a plain directory, like in the
//! attachment store: a junction or a link is never entered or written
//! through. Everything here is blocking file work; callers run it on a
//! blocking thread.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use navak_core::model::SessionId;

use crate::attachments::{is_plain_dir, is_plain_file, is_session_name};

/// Base64 characters decoded per step: a multiple of four, so every step but
/// the last is whole groups.
const DECODE_STEP: usize = 64 * 1024;

/// Limits of the feed picture cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedImageLimits {
    /// All cached files together, in bytes.
    pub max_bytes: u64,
    /// How many files the cache keeps.
    pub max_files: usize,
    /// Largest single picture, decoded.
    pub max_picture_bytes: u64,
}

impl Default for FeedImageLimits {
    /// 128 MiB and 256 files: a few screens of pictures for every open
    /// window; a picture of up to 5 MiB, as `sessions.image` serves.
    fn default() -> Self {
        Self {
            max_bytes: 128 * 1024 * 1024,
            max_files: 256,
            max_picture_bytes: 5 * 1024 * 1024,
        }
    }
}

/// Why a picture could not be cached.
#[derive(Debug, thiserror::Error)]
pub enum FeedImageError {
    /// The picture is larger than [`FeedImageLimits::max_picture_bytes`].
    #[error("the picture is {bytes} bytes; at most {max} are served")]
    TooLarge {
        /// Decoded size.
        bytes: u64,
        /// The limit.
        max: u64,
    },
    /// The transcript's base64 does not decode.
    #[error("the picture in the transcript is not valid base64")]
    BadData,
    /// The session was deleted meanwhile, or its id is not a plain name.
    #[error("no such session")]
    NoSession,
    /// A directory of the cache is a link, not a plain directory.
    #[error("the picture cache directory is a link, not a plain directory")]
    Redirected,
    /// The disk failed.
    #[error("the picture cache failed: {0}")]
    Io(#[from] io::Error),
}

/// A picture in the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedImage {
    /// The file; exactly the picture's bytes.
    pub path: PathBuf,
    /// MIME type.
    pub media_type: String,
    /// Size of the file.
    pub bytes: u64,
}

#[derive(Debug)]
struct Entry {
    path: PathBuf,
    media_type: String,
    bytes: u64,
    /// When it was last asked for, in [`Index::clock`] ticks.
    used: u64,
}

#[derive(Debug, Default)]
struct Index {
    entries: HashMap<(SessionId, String), Entry>,
    total: u64,
    clock: u64,
    /// Sessions deleted in this engine run: no picture may recreate them.
    deleted: HashSet<SessionId>,
    /// The root as the system resolved it when the first picture was
    /// written. Every file is checked against it before it is served or
    /// deleted: a root, or any directory above it, that was moved or turned
    /// into a link since then resolves elsewhere and is not trusted.
    anchor: Option<PathBuf>,
    /// Files pushed out of the index that could not be deleted yet (another
    /// process holds them open). They still count against the limits and are
    /// deleted again before every new picture.
    stuck: Vec<(PathBuf, u64)>,
    /// Pictures being written: their room is held in `total` and here.
    reserved: usize,
}

impl Index {
    /// Files on disk the cache answers for, and those being written.
    fn files(&self) -> usize {
        self.entries.len() + self.stuck.len() + self.reserved
    }
}

/// The cache of feed pictures under one root directory.
#[derive(Debug)]
pub struct FeedImageCache {
    root: PathBuf,
    limits: FeedImageLimits,
    index: Mutex<Index>,
    work: Mutex<()>,
}

/// Held while one picture is found and written; see [`FeedImageCache::work`].
#[derive(Debug)]
pub struct WorkGuard<'a> {
    _held: MutexGuard<'a, ()>,
}

impl FeedImageCache {
    /// A cache under `root`; nothing is created until the first picture.
    pub fn new(root: impl Into<PathBuf>, limits: FeedImageLimits) -> Self {
        Self {
            root: root.into(),
            limits,
            index: Mutex::new(Index::default()),
            work: Mutex::new(()),
        }
    }

    /// The limits in force.
    pub fn limits(&self) -> &FeedImageLimits {
        &self.limits
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets one caller at a time find and write a picture, so the engine
    /// holds at most one picture in memory however many clients ask at once.
    /// Take it before reading the picture's source, then check
    /// [`Self::get`] again: another caller may have written it meanwhile.
    pub fn work(&self) -> WorkGuard<'_> {
        WorkGuard {
            _held: self.work.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }

    /// Removes everything under the root; done when the engine starts. A
    /// root that is a link loses only the link.
    ///
    /// # Errors
    /// The disk failed.
    pub fn clear(&self) -> io::Result<()> {
        let mut index = self.index();
        index.entries.clear();
        index.stuck.clear();
        index.total = 0;
        index.anchor = None;
        remove_tree(&self.root)
    }

    /// The cached picture, when its file is still there and whole.
    pub fn get(&self, session: &SessionId, image_id: &str) -> Option<CachedImage> {
        let mut index = self.index();
        let key = (session.clone(), image_id.to_owned());
        let entry = index.entries.get(&key)?;
        let intact = fs::symlink_metadata(&entry.path)
            .is_ok_and(|m| m.is_file() && m.len() == entry.bytes && is_plain_file(&entry.path))
            && self.resolves_inside(&index, &entry.path) == Some(true);
        if !intact {
            // Forgotten, not deleted: a file that resolves elsewhere is not ours to delete.
            if let Some(gone) = index.entries.remove(&key) {
                index.total = index.total.saturating_sub(gone.bytes);
            }
            return None;
        }
        index.clock += 1;
        let clock = index.clock;
        let entry = index.entries.get_mut(&key)?;
        entry.used = clock;
        Some(CachedImage {
            path: entry.path.clone(),
            media_type: entry.media_type.clone(),
            bytes: entry.bytes,
        })
    }

    /// Decodes `base64` into a new file for `image_id` of `session` and
    /// returns it; older pictures are pushed out past the limits. The text
    /// may hold whitespace (wrapped lines); it is removed in place.
    ///
    /// # Errors
    /// [`FeedImageError::TooLarge`] past the picture limit (nothing is
    /// written), [`FeedImageError::BadData`] for text that is not base64,
    /// [`FeedImageError::NoSession`] when the session went meanwhile.
    pub fn insert(
        &self,
        session: &SessionId,
        image_id: &str,
        media_type: &str,
        base64: &mut String,
    ) -> Result<CachedImage, FeedImageError> {
        if !is_session_name(session.as_str()) {
            return Err(FeedImageError::NoSession);
        }
        base64.retain(|c| !c.is_ascii_whitespace());
        let bytes = navak_agents::image::decoded_len(base64);
        if bytes > self.limits.max_picture_bytes {
            return Err(FeedImageError::TooLarge {
                bytes,
                max: self.limits.max_picture_bytes,
            });
        }
        let dir = {
            let mut index = self.index();
            if index.deleted.contains(session) {
                return Err(FeedImageError::NoSession);
            }
            self.retry_stuck(&mut index);
            // Room is made before the picture is written, and held for it, so
            // the cache never publishes past its limits and two inserts never
            // count on the same room.
            index.total = index.total.saturating_add(bytes);
            index.reserved += 1;
            self.evict(&mut index, None);
            if index.total > self.limits.max_bytes || index.files() > self.limits.max_files {
                Self::release(&mut index, bytes);
                return Err(FeedImageError::Io(io::Error::other(
                    "the picture cache is full of files that cannot be deleted yet",
                )));
            }
            match self.ensure_session_dir(&mut index, session) {
                Ok(dir) => dir,
                Err(err) => {
                    Self::release(&mut index, bytes);
                    return Err(err);
                }
            }
        };
        // Kept for the life of the entry and sent with every hit: bounded.
        let media_type = navak_agents::image::known_media_type(media_type);
        let name = format!(
            "{}.{}",
            uuid::Uuid::new_v4().simple(),
            extension_of(media_type)
        );
        let path = dir.join(&name);
        let partial = dir.join(format!("{name}.part"));
        let written = write_decoded(&partial, base64).and_then(|written| {
            fs::rename(&partial, &path)?;
            Ok(written)
        });
        let mut index = self.index();
        Self::release(&mut index, bytes);
        let written = match written {
            Ok(written) => written,
            Err(err) => {
                let _ = fs::remove_file(&partial);
                return Err(err);
            }
        };
        if index.deleted.contains(session) {
            // Deleted while the file was written: it must not outlive it.
            let _ = fs::remove_file(&path);
            return Err(FeedImageError::NoSession);
        }
        index.clock += 1;
        let entry = Entry {
            path: path.clone(),
            media_type: media_type.to_owned(),
            bytes: written,
            used: index.clock,
        };
        let key = (session.clone(), image_id.to_owned());
        index.total += written;
        if let Some(old) = index.entries.insert(key.clone(), entry) {
            self.discard(&mut index, old.path, old.bytes);
        }
        self.evict(&mut index, Some(&key));
        Ok(CachedImage {
            path,
            media_type: media_type.to_owned(),
            bytes: written,
        })
    }

    /// Pushes out the least recently used pictures, never `keep`, until the
    /// cache is within its limits.
    fn evict(&self, index: &mut Index, keep: Option<&(SessionId, String)>) {
        while index.total > self.limits.max_bytes || index.files() > self.limits.max_files {
            let oldest = index
                .entries
                .iter()
                .filter(|(key, _)| Some(*key) != keep)
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else {
                return;
            };
            if let Some(gone) = index.entries.remove(&oldest) {
                // A client may still be reading it; it can ask again.
                self.discard(index, gone.path, gone.bytes);
            }
        }
    }

    /// Deletes the session's pictures; none may be added for it afterwards.
    ///
    /// # Errors
    /// The disk failed.
    pub fn remove_session(&self, session: &SessionId) -> io::Result<()> {
        let mut index = self.index();
        index.deleted.insert(session.clone());
        let keys: Vec<_> = index
            .entries
            .keys()
            .filter(|(owner, _)| owner == session)
            .cloned()
            .collect();
        for key in keys {
            if let Some(gone) = index.entries.remove(&key) {
                self.discard(&mut index, gone.path, gone.bytes);
            }
        }
        if !is_session_name(session.as_str()) {
            return Ok(());
        }
        let Some(anchor) = index.anchor.clone() else {
            // Nothing was written in this run, and the start emptied the cache.
            return Ok(());
        };
        let dir = self.root.join(session.as_str());
        match fs::canonicalize(&dir) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
            Ok(real) if real == anchor.join(session.as_str()) && is_plain_dir(&dir) => {
                remove_tree(&dir)
            }
            Ok(_) => Err(io::Error::other(
                "the picture cache directory moved or became a link; nothing was deleted through it",
            )),
        }
    }

    /// Whether `path`, below the root, still resolves to the same place
    /// below the root as first resolved; `None` when it does not exist.
    fn resolves_inside(&self, index: &Index, path: &Path) -> Option<bool> {
        let (Some(anchor), Ok(relative)) = (&index.anchor, path.strip_prefix(&self.root)) else {
            return Some(false);
        };
        match fs::canonicalize(path) {
            Ok(real) => Some(real == anchor.join(relative)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(_) => Some(false),
        }
    }

    /// Deletes a file the cache wrote, whose `bytes` are in the total. It
    /// leaves the total only once it is really gone, or once it resolves
    /// outside the cache (then it is forgotten, never deleted through a link).
    fn discard(&self, index: &mut Index, path: PathBuf, bytes: u64) {
        let gone = match self.resolves_inside(index, &path) {
            None | Some(false) => true,
            Some(true) => match fs::remove_file(&path) {
                Ok(()) => true,
                Err(err) => err.kind() == io::ErrorKind::NotFound,
            },
        };
        if gone {
            index.total = index.total.saturating_sub(bytes);
        } else {
            index.stuck.push((path, bytes));
        }
    }

    /// Gives back the room held for a picture of `bytes` being written.
    fn release(index: &mut Index, bytes: u64) {
        index.total = index.total.saturating_sub(bytes);
        index.reserved = index.reserved.saturating_sub(1);
    }

    /// Tries again to delete the files that could not be deleted before.
    fn retry_stuck(&self, index: &mut Index) {
        for (path, bytes) in std::mem::take(&mut index.stuck) {
            self.discard(index, path, bytes);
        }
    }

    /// How many pictures and bytes the cache holds.
    pub fn usage(&self) -> (usize, u64) {
        let index = self.index();
        (index.files(), index.total)
    }

    fn ensure_session_dir(
        &self,
        index: &mut Index,
        session: &SessionId,
    ) -> Result<PathBuf, FeedImageError> {
        fs::create_dir_all(&self.root)?;
        if !is_plain_dir(&self.root) {
            return Err(FeedImageError::Redirected);
        }
        let anchor = match &index.anchor {
            Some(anchor) => anchor.clone(),
            None => index.anchor.insert(fs::canonicalize(&self.root)?).clone(),
        };
        let dir = self.root.join(session.as_str());
        if fs::symlink_metadata(&dir).is_err() {
            fs::create_dir(&dir)?;
        }
        if !is_plain_dir(&dir) || fs::canonicalize(&dir)? != anchor.join(session.as_str()) {
            return Err(FeedImageError::Redirected);
        }
        Ok(dir)
    }
}

/// Deletes a directory tree, or only the link when `path` is one.
fn remove_tree(path: &Path) -> io::Result<()> {
    let removed = if is_plain_dir(path) {
        fs::remove_dir_all(path)
    } else if fs::symlink_metadata(path).is_ok() {
        // A junction: `remove_dir` takes the link, never its target.
        fs::remove_dir(path).or_else(|_| fs::remove_file(path))
    } else {
        Ok(())
    };
    match removed {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Decodes `base64` into a new file a step at a time, so the decoded
/// picture is never in memory whole. Returns the bytes written.
fn write_decoded(path: &Path, base64: &str) -> Result<u64, FeedImageError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let mut written = 0u64;
    let text = base64.as_bytes();
    for step in text.chunks(DECODE_STEP) {
        // Only ASCII is left after the whitespace is gone, else this fails.
        let step = std::str::from_utf8(step).map_err(|_| FeedImageError::BadData)?;
        let bytes = navak_agents::base64::decode(step).map_err(|_| FeedImageError::BadData)?;
        file.write_all(&bytes)?;
        written += bytes.len() as u64;
    }
    file.sync_all()?;
    Ok(written)
}

/// The file extension of a picture type; never taken from the data.
fn extension_of(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "bin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_3X2: &str = "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII=";

    fn sid(id: &str) -> SessionId {
        SessionId(id.to_owned())
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "navak-feed-images-{name}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn insert(cache: &FeedImageCache, session: &str, id: &str, text: &str) -> CachedImage {
        let mut text = text.to_owned();
        cache
            .insert(&sid(session), id, "image/png", &mut text)
            .unwrap()
    }

    #[test]
    fn a_picture_should_become_a_file_with_exactly_its_bytes() {
        let root = temp("bytes");
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        // Wrapped like some writers store it.
        let wrapped = format!("{}\n{}", &PNG_3X2[..40], &PNG_3X2[40..]);
        let cached = insert(&cache, "s1", "t:a:0", &wrapped);

        let expected = navak_agents::base64::decode(PNG_3X2).unwrap();
        assert_eq!(fs::read(&cached.path).unwrap(), expected);
        assert_eq!(cached.bytes, expected.len() as u64);
        assert!(cached.path.starts_with(root.join("s1")));
        assert_eq!(cached.path.extension().unwrap(), "png");
        assert_eq!(cache.get(&sid("s1"), "t:a:0"), Some(cached));
        // No temporary file is left behind.
        assert_eq!(fs::read_dir(root.join("s1")).unwrap().count(), 1);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_big_text_should_be_decoded_in_steps_to_the_same_bytes() {
        let root = temp("steps");
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let bytes: Vec<u8> = (0..200_001u32).map(|i| (i % 251) as u8).collect();
        let cached = insert(&cache, "s1", "t:a:0", &navak_agents::base64::encode(&bytes));
        assert_eq!(fs::read(&cached.path).unwrap(), bytes);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_file_name_should_not_come_from_the_picture_id() {
        let root = temp("names");
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let hostile = r"..\..\evil:stream\CON";
        let cached = insert(&cache, "s1", hostile, PNG_3X2);
        let name = cached.path.file_name().unwrap().to_str().unwrap();

        assert_eq!(cached.path.parent(), Some(root.join("s1").as_path()));
        assert!(name.len() == 36 && name.ends_with(".png"), "{name}");
        assert!(name[..32].bytes().all(|b| b.is_ascii_hexdigit()));
        // An unknown type gets a fixed extension, not one from the data.
        let mut text = PNG_3X2.to_owned();
        let odd = cache
            .insert(&sid("s1"), "t:b:0", "image/../../x", &mut text)
            .unwrap();
        assert_eq!(odd.path.extension().unwrap(), "bin");
        assert_eq!(odd.path.parent(), Some(root.join("s1").as_path()));
        // A session id that is not a plain name never becomes a directory.
        let mut text = PNG_3X2.to_owned();
        assert!(matches!(
            cache.insert(&sid(r"..\up"), "t:a:0", "image/png", &mut text),
            Err(FeedImageError::NoSession)
        ));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_picture_past_the_limit_should_be_refused_before_anything_is_written() {
        let root = temp("large");
        let limits = FeedImageLimits {
            max_picture_bytes: 10,
            ..FeedImageLimits::default()
        };
        let cache = FeedImageCache::new(&root, limits);
        let mut text = PNG_3X2.to_owned();
        let refused = cache.insert(&sid("s1"), "t:a:0", "image/png", &mut text);
        assert!(
            matches!(refused, Err(FeedImageError::TooLarge { max: 10, .. })),
            "{refused:?}"
        );
        assert!(!root.exists());
    }

    #[test]
    fn text_that_is_not_base64_should_leave_no_file() {
        let root = temp("bad");
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let mut text = "aGVs*G8=".to_owned();
        let refused = cache.insert(&sid("s1"), "t:a:0", "image/png", &mut text);
        assert!(
            matches!(refused, Err(FeedImageError::BadData)),
            "{refused:?}"
        );
        assert_eq!(fs::read_dir(root.join("s1")).unwrap().count(), 0);
        assert_eq!(cache.usage(), (0, 0));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_least_recently_asked_pictures_should_go_past_the_limits() {
        let root = temp("evict");
        let one = navak_agents::base64::decode(PNG_3X2).unwrap().len() as u64;
        let limits = FeedImageLimits {
            max_bytes: 3 * one,
            max_files: 10,
            ..FeedImageLimits::default()
        };
        let cache = FeedImageCache::new(&root, limits);
        let a = insert(&cache, "s1", "a", PNG_3X2);
        let b = insert(&cache, "s1", "b", PNG_3X2);
        let _c = insert(&cache, "s2", "c", PNG_3X2);
        // `a` is asked for again, so `b` is now the oldest.
        assert!(cache.get(&sid("s1"), "a").is_some());
        let _d = insert(&cache, "s2", "d", PNG_3X2);

        assert_eq!(cache.usage(), (3, 3 * one));
        assert!(cache.get(&sid("s1"), "b").is_none());
        assert!(!b.path.exists());
        assert!(a.path.exists());

        // The count limit works the same way.
        let limits = FeedImageLimits {
            max_files: 2,
            ..FeedImageLimits::default()
        };
        let counted = FeedImageCache::new(root.join("count"), limits);
        let first = insert(&counted, "s1", "1", PNG_3X2);
        insert(&counted, "s1", "2", PNG_3X2);
        insert(&counted, "s1", "3", PNG_3X2);
        assert_eq!(counted.usage().0, 2);
        assert!(!first.path.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_removed_from_outside_should_be_a_miss() {
        let root = temp("gone");
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let cached = insert(&cache, "s1", "a", PNG_3X2);
        fs::remove_file(&cached.path).unwrap();
        assert_eq!(cache.get(&sid("s1"), "a"), None);
        assert_eq!(cache.usage(), (0, 0));
        // Cut short: also a miss.
        let cached = insert(&cache, "s1", "a", PNG_3X2);
        fs::write(&cached.path, b"x").unwrap();
        assert_eq!(cache.get(&sid("s1"), "a"), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn deleting_a_session_should_remove_its_pictures_for_good() {
        let root = temp("delete");
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let mine = insert(&cache, "s1", "a", PNG_3X2);
        let other = insert(&cache, "s2", "a", PNG_3X2);
        cache.remove_session(&sid("s1")).unwrap();

        assert!(!root.join("s1").exists());
        assert!(!mine.path.exists() && other.path.exists());
        assert_eq!(cache.get(&sid("s1"), "a"), None);
        assert_eq!(cache.usage().0, 1);
        let mut text = PNG_3X2.to_owned();
        assert!(matches!(
            cache.insert(&sid("s1"), "b", "image/png", &mut text),
            Err(FeedImageError::NoSession)
        ));
        assert!(!root.join("s1").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn clearing_should_empty_the_cache_and_its_directory() {
        let root = temp("clear");
        // What a previous engine run left.
        fs::create_dir_all(root.join("old")).unwrap();
        fs::write(root.join("old").join("x.png"), b"x").unwrap();
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let cached = insert(&cache, "s1", "a", PNG_3X2);
        cache.clear().unwrap();

        assert!(!root.exists());
        assert!(!cached.path.exists());
        assert_eq!(cache.usage(), (0, 0));
        assert_eq!(cache.get(&sid("s1"), "a"), None);
        // Clearing a cache that never existed is fine.
        cache.clear().unwrap();
    }

    #[test]
    fn a_session_directory_that_is_a_junction_should_not_be_written_through() {
        let root = temp("junction");
        let target = temp("junction-target");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&target).unwrap();
        let link = root.join("s1");
        junction(&link, &target);
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let mut text = PNG_3X2.to_owned();
        let refused = cache.insert(&sid("s1"), "a", "image/png", &mut text);
        assert!(
            matches!(refused, Err(FeedImageError::Redirected)),
            "{refused:?}"
        );
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        // Clearing takes the link, never what it points at.
        fs::write(target.join("keep"), b"k").unwrap();
        cache.clear().unwrap();
        assert!(target.join("keep").exists());
        fs::remove_dir_all(&target).unwrap();
    }

    #[cfg(unix)]
    fn junction(link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let made = navak_win::spawn::command("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    /// The cache root is moved away and a link to another directory, holding
    /// a file of the same name and size, takes its place.
    fn swap_root_for_a_link(root: &Path, cached: &CachedImage) -> PathBuf {
        let moved = root.with_extension("moved");
        fs::rename(root, &moved).unwrap();
        let outside = temp("outside");
        let relative = cached.path.strip_prefix(root).unwrap();
        fs::create_dir_all(outside.join(relative).parent().unwrap()).unwrap();
        fs::copy(moved.join(relative), outside.join(relative)).unwrap();
        junction(root, &outside);
        outside
    }

    #[test]
    fn a_cache_hit_should_not_be_served_through_a_root_that_became_a_link() {
        let root = temp("hit-link");
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let cached = insert(&cache, "s1", "a", PNG_3X2);
        let outside = swap_root_for_a_link(&root, &cached);

        let hit = cache.get(&sid("s1"), "a");

        assert_eq!(hit, None, "a picture was served from outside the cache");
        let _ = fs::remove_dir(&root);
        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(root.with_extension("moved"));
    }

    #[test]
    fn deleting_a_session_should_not_remove_files_through_a_root_that_became_a_link() {
        let root = temp("cleanup-link");
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let cached = insert(&cache, "s1", "a", PNG_3X2);
        let outside = swap_root_for_a_link(&root, &cached);
        let relative = cached.path.strip_prefix(&root).unwrap().to_owned();

        let _ = cache.remove_session(&sid("s1"));

        assert!(
            outside.join(&relative).exists(),
            "a file outside the cache was deleted"
        );
        let _ = fs::remove_dir(&root);
        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(root.with_extension("moved"));
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_cannot_be_deleted_should_still_count_against_the_limits() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let root = temp("stuck");
        let limits = FeedImageLimits {
            max_files: 2,
            ..FeedImageLimits::default()
        };
        let cache = FeedImageCache::new(&root, limits);
        let first = insert(&cache, "s1", "a", PNG_3X2);
        insert(&cache, "s1", "b", PNG_3X2);
        // Opened without sharing deletion, like a viewer holding the file.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&first.path)
            .unwrap();

        // `a` cannot go, so `b` goes too to make room for `c`.
        let third = insert(&cache, "s1", "c", PNG_3X2);
        let while_held = cache.usage();
        drop(held);
        insert(&cache, "s1", "d", PNG_3X2);
        let on_disk = fs::read_dir(first.path.parent().unwrap()).unwrap().count();

        assert_eq!(
            (while_held, cache.usage(), on_disk, first.path.exists()),
            ((2, 2 * third.bytes), (2, 2 * third.bytes), 2, false),
            "the stuck file was not counted until it was gone"
        );
        cache.clear().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_picture_that_does_not_fit_beside_locked_files_should_be_refused() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let root = temp("full");
        let limits = FeedImageLimits {
            max_files: 1,
            ..FeedImageLimits::default()
        };
        let cache = FeedImageCache::new(&root, limits);
        let first = insert(&cache, "s1", "a", PNG_3X2);
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&first.path)
            .unwrap();

        let mut text = PNG_3X2.to_owned();
        let refused = cache.insert(&sid("s1"), "b", "image/png", &mut text);
        let while_held = cache.usage();
        drop(held);
        let mut text = PNG_3X2.to_owned();
        let retried = cache.insert(&sid("s1"), "c", "image/png", &mut text);

        assert!(
            refused.is_err() && while_held == (1, first.bytes),
            "a picture went past the limits beside a locked one: {refused:?}, usage {while_held:?}"
        );
        assert!(
            retried.is_ok() && cache.usage() == (1, first.bytes),
            "{retried:?}"
        );
        cache.clear().unwrap();
    }

    #[test]
    fn a_long_made_up_media_type_should_not_be_kept_or_answered() {
        let root = temp("media-type");
        let cache = FeedImageCache::new(&root, FeedImageLimits::default());
        let declared = format!("image/png{}", "x".repeat(100_000));
        let mut text = PNG_3X2.to_owned();

        let cached = cache.insert(&sid("s1"), "a", &declared, &mut text).unwrap();
        let hit = cache.get(&sid("s1"), "a").unwrap();

        assert!(
            cached.media_type.len() <= 32 && hit.media_type.len() <= 32,
            "the cache kept a media type of {} bytes",
            hit.media_type.len()
        );
        cache.clear().unwrap();
    }
}

//! Diffs and pictures for `--feed-media 1`: the edit of every turn goes
//! round a small multi-edit numbered like `cat -n`, long lines, control
//! characters and an empty side, and one turn edits 5,000 lines; the user's
//! messages carry pictures (a small PNG, a 4000×3000 JPEG of about 5 MB, a
//! broken one, one larger than the engine sends) and some tool results a
//! small PNG. `sessions.image` serves them, as bytes or as files
//! ([`Spool`]).

use std::fs::File;
use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use base64::Engine as _;
use navak_core::event::ImageRef;
use navak_ipc::{ErrorCode, ImageData, ImageFile, RpcError};
use serde_json::{Value, json};

/// Width and height of the large photo.
const BIG: (u32, u32) = (4000, 3000);
/// Width and height of the small picture.
const SMALL: (u32, u32) = (256, 160);

fn small_png() -> &'static Vec<u8> {
    static PNG: OnceLock<Vec<u8>> = OnceLock::new();
    PNG.get_or_init(|| {
        let picture = image::RgbImage::from_fn(SMALL.0, SMALL.1, |x, y| {
            // One gradient across the whole width, so the picture has no
            // repeat that could pass for two copies.
            image::Rgb([(x * 255 / SMALL.0) as u8, (y as u8).wrapping_add(60), 180])
        });
        encode(
            image::DynamicImage::ImageRgb8(picture),
            image::ImageFormat::Png,
        )
    })
}

/// A photo-like JPEG: smooth colour with grain, so it neither compresses
/// to nothing nor passes the engine's 5 MiB.
fn big_jpeg() -> &'static Vec<u8> {
    static JPEG: OnceLock<Vec<u8>> = OnceLock::new();
    JPEG.get_or_init(|| {
        let mut rng = fastrand::Rng::with_seed(11);
        let picture = image::RgbImage::from_fn(BIG.0, BIG.1, |x, y| {
            let wave = ((x as f32 / 37.).sin() * (y as f32 / 23.).cos() * 60.) as i32;
            let grain = rng.i32(-22..22);
            let channel = |base: i32| (base + wave + grain).clamp(0, 255) as u8;
            image::Rgb([
                channel((x * 200 / BIG.0) as i32),
                channel((y * 180 / BIG.1) as i32 + 40),
                channel(140),
            ])
        });
        let mut bytes = Cursor::new(Vec::new());
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 88);
        if let Err(error) = picture.write_with_encoder(encoder) {
            eprintln!("cannot encode the photo: {error}");
        }
        bytes.into_inner()
    })
}

fn encode(picture: image::DynamicImage, format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    if let Err(error) = picture.write_to(&mut bytes, format) {
        eprintln!("cannot encode a picture: {error}");
    }
    bytes.into_inner()
}

/// The size of the large photo, read once at start.
pub(crate) fn big_bytes() -> u64 {
    big_jpeg().len() as u64
}

fn reference(id: String) -> ImageRef {
    let (media_type, bytes, size) = match id.split('-').next().unwrap_or_default() {
        "small" => ("image/png", small_png().len() as u64, Some(SMALL)),
        "big" => ("image/jpeg", big_bytes(), Some(BIG)),
        "broken" => ("image/png", 2_048, Some((800, 600))),
        _ => ("image/png", 9_400_000, Some((6000, 4000))),
    };
    ImageRef {
        id,
        media_type: media_type.to_owned(),
        bytes,
        width: size.map(|s| s.0),
        height: size.map(|s| s.1),
    }
}

/// The pictures of the user's message in turn `n`.
pub(crate) fn user_images(n: usize) -> Vec<ImageRef> {
    let ids: Vec<String> = match n % 4 {
        0 => vec![format!("small-{n}"), format!("big-{n}")],
        1 => vec![format!("big-{n}")],
        2 => vec![format!("broken-{n}"), format!("huge-{n}")],
        _ => vec![format!("big-{n}")],
    };
    ids.into_iter().map(reference).collect()
}

/// The pictures of the last tool result of turn `n`.
pub(crate) fn tool_images(n: usize) -> Vec<ImageRef> {
    if n % 2 == 1 {
        vec![reference(format!("small-t{n}"))]
    } else {
        Vec::new()
    }
}

/// A PNG signature with garbage after it.
fn broken_png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0..2_040).map(|i| (i * 7) as u8));
    bytes
}

/// The pictures served as files, written where the real engine keeps its
/// picture cache: `<data>/feed-images/<session>/`, under the data directory
/// of the environment the engine runs in (the window resolves the same one
/// and reads nothing elsewhere).
///
/// A session's files are written when its first picture is asked for. Each
/// file is created delete-on-close and stays open while the engine runs, so
/// the system removes it when the engine ends, killed or not; the window
/// can still read it, since files are opened sharing deletion. The session
/// folders go when the spool is dropped; empty ones left by a killed run
/// are removed at start.
pub(crate) struct Spool {
    /// `<data>/feed-images`.
    root: PathBuf,
    files: Mutex<Vec<Spooled>>,
}

/// One picture of one session on disk.
struct Spooled {
    session: String,
    kind: &'static str,
    path: PathBuf,
    bytes: u64,
    /// Open while the engine runs; closing it deletes the file.
    _handle: File,
}

impl Spool {
    /// A spool for the engine whose data directory is `data_dir`.
    pub(crate) fn create(data_dir: &Path) -> std::io::Result<Self> {
        let root = navak_app::media::file::feed_images_dir(data_dir);
        std::fs::create_dir_all(&root)?;
        if let Ok(entries) = std::fs::read_dir(&root) {
            // Only the stand-in's own sessions, and only an empty folder: one
            // in use holds files.
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with("fake-") {
                    let _ = std::fs::remove_dir(entry.path());
                }
            }
        }
        Ok(Self {
            root,
            files: Mutex::new(Vec::new()),
        })
    }

    /// `sessions.image` with `as_file`, for a picture of `session`.
    pub(crate) fn image_file(&self, session: &str, image_id: &str) -> Result<ImageFile, RpcError> {
        let kind = image_id.split('-').next().unwrap_or_default();
        if kind == "huge" {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                "the picture is 9400000 bytes, more than 5242880",
            ));
        }
        let (kind, name, media_type): (&'static str, &str, &str) = match kind {
            "small" => ("small", "small.png", "image/png"),
            "big" => ("big", "big.jpg", "image/jpeg"),
            "broken" => ("broken", "broken.png", "image/png"),
            _ => return Err(RpcError::new(ErrorCode::NotFound, "no such picture")),
        };
        let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        let known = files
            .iter()
            .find(|file| file.session == session && file.kind == kind)
            .map(|file| (file.path.clone(), file.bytes));
        let (path, bytes) = match known {
            Some(found) => found,
            None => {
                let dir = self.root.join(session);
                let path = dir.join(name);
                let content = match kind {
                    "small" => small_png().clone(),
                    "big" => big_jpeg().clone(),
                    _ => broken_png(),
                };
                let file = std::fs::create_dir_all(&dir)
                    .and_then(|()| create_temporary(&path))
                    .and_then(|mut file| {
                        file.write_all(&content)?;
                        file.flush()?;
                        Ok(file)
                    })
                    .map_err(|error| {
                        RpcError::internal(format!("cannot write the picture: {error}"))
                    })?;
                let bytes = content.len() as u64;
                files.push(Spooled {
                    session: session.to_owned(),
                    kind,
                    path: path.clone(),
                    bytes,
                    _handle: file,
                });
                (path, bytes)
            }
        };
        Ok(ImageFile {
            image_id: image_id.to_owned(),
            media_type: media_type.to_owned(),
            path: path.to_string_lossy().into_owned(),
            bytes,
        })
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        let files = std::mem::take(self.files.get_mut().unwrap_or_else(PoisonError::into_inner));
        let dirs: Vec<PathBuf> = files
            .iter()
            .filter_map(|file| file.path.parent().map(Path::to_path_buf))
            .collect();
        // The handles go first: each takes its file with it.
        drop(files);
        for dir in dirs {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

#[cfg(windows)]
fn create_temporary(path: &std::path::Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const DELETE: u32 = 0x0001_0000;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
}

#[cfg(not(windows))]
fn create_temporary(path: &std::path::Path) -> std::io::Result<File> {
    // The stand-in engine serves a named pipe, so it runs on Windows; here
    // the files stay until removed by hand.
    File::create_new(path)
}

/// `sessions.image`.
pub(crate) fn image(image_id: &str) -> Result<ImageData, RpcError> {
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let (media_type, data) = match image_id.split('-').next().unwrap_or_default() {
        "small" => ("image/png", encode(small_png())),
        "big" => ("image/jpeg", encode(big_jpeg())),
        "broken" => ("image/png", encode(&broken_png())),
        "huge" => {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                "the picture is 9400000 bytes, more than 5242880",
            ));
        }
        _ => return Err(RpcError::new(ErrorCode::NotFound, "no such picture")),
    };
    Ok(ImageData {
        image_id: image_id.to_owned(),
        media_type: media_type.to_owned(),
        data,
    })
}

/// The edit of turn `n`; `huge` makes it 5,000 lines.
pub(crate) fn edit(n: usize, huge: bool) -> (&'static str, Value, String) {
    if huge {
        let line = |k: usize, changed: bool| {
            if changed {
                format!("    let value_{k} = compute_twice({k}, &mut state); // changed\n")
            } else {
                format!("    let value_{k} = compute({k}, &mut state);\n")
            }
        };
        let old: String = (0..5000).map(|k| line(k, false)).collect();
        let new: String = (0..5000).map(|k| line(k, k % 50 == 7)).collect();
        return (
            "Edit",
            json!({ "file_path": "crates/demo/src/generated.rs", "old_string": old, "new_string": new }),
            "The file crates/demo/src/generated.rs has been updated successfully.".to_owned(),
        );
    }
    match n % 5 {
        0 => {
            let snippet: String = [
                "pub fn header(&self) -> impl IntoElement {",
                "    h_flex().gap_2().child(self.summary.clone())",
                "        .child(self.time())",
                "}",
                "",
                "fn lines(text: &str) -> usize {",
                "    text.lines().count()",
                "}",
            ]
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{:>6}\u{2192}{line}\n", 39 + i))
            .collect();
            (
                "MultiEdit",
                json!({
                    "file_path": "crates/navak-app/src/feed/tool_card.rs",
                    "edits": [
                        {
                            "old_string": "    h_flex().gap_2().child(self.name.clone())\n",
                            "new_string": "    h_flex().gap_2().child(self.summary.clone())\n        .child(self.time())\n",
                        },
                        {
                            "old_string": "    text.lines().count() + 1\n",
                            "new_string": "    text.lines().count()\n",
                        },
                    ],
                }),
                format!(
                    "The file crates/navak-app/src/feed/tool_card.rs has been updated. Here's the result of running `cat -n` on a snippet of the edited file:\n{snippet}"
                ),
            )
        }
        1 => {
            let long = |word: &str| {
                format!(
                    "const QUERY: &str = \"{}\";\n",
                    format!("{word} ").repeat(400)
                )
            };
            (
                "Edit",
                json!({
                    "file_path": "src/query.rs",
                    "old_string": long("select"),
                    "new_string": long("SELECT"),
                }),
                "The file src/query.rs has been updated successfully.".to_owned(),
            )
        }
        2 => (
            "Edit",
            json!({
                "file_path": "assets/blob.bin",
                "old_string": "\u{0}\u{1}\u{2}PK\u{3}\u{4}\u{0}\u{0}\n\u{7f}ELF\u{2}\u{1}",
                "new_string": "\u{0}\u{1}\u{2}PK\u{3}\u{4}\u{0}\u{1}\n\u{7f}ELF\u{2}\u{1}",
            }),
            "The file assets/blob.bin has been updated successfully.".to_owned(),
        ),
        3 => (
            "Edit",
            json!({
                "file_path": "docs/notes.md",
                "old_string": "",
                "new_string": "## Новый раздел\n\nТекст без пары: старая сторона пустая.\n",
            }),
            "The file docs/notes.md has been updated successfully.".to_owned(),
        ),
        _ => {
            let old: String = (1..=60).map(|k| format!("line {k}: ёлка\n")).collect();
            let new = old
                .replace("line 5: ёлка\n", "line 5: сосна\n")
                .replace("line 50: ёлка\n", "line 50: ель\nline 50a: ель\n");
            (
                "Edit",
                json!({ "file_path": "docs/trees.txt", "old_string": old, "new_string": new }),
                "The file docs/trees.txt has been updated successfully.".to_owned(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use navak_app::media::{FileFailure, ImageFailure, ImageStores, scale_file};

    use super::*;

    #[test]
    fn a_picture_served_as_a_file_lies_where_the_window_reads_pictures() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let session = "fake-00001-0000abcd";
        let stores = ImageStores::under(dir.path());
        let spool = Spool::create(dir.path()).unwrap_or_else(|e| panic!("{e}"));
        for image_id in ["small-0", "big-0", "small-t1"] {
            let file = spool
                .image_file(session, image_id)
                .unwrap_or_else(|e| panic!("{image_id}: {e:?}"));
            let path = Path::new(&file.path);
            assert!(path.is_absolute(), "{}", file.path);
            let admitted = stores.admit(path, session);
            assert!(
                admitted.is_ok(),
                "the window refuses the fake engine's {image_id} at {}: {admitted:?}",
                file.path
            );
            let decoded = scale_file(path, file.bytes, &stores, session, 64, 64);
            assert!(decoded.is_ok(), "{image_id}: {:?}", decoded.err());
            // Another session's window does not read it.
            assert_eq!(
                stores.admit(path, "fake-00002-0000abcd").err(),
                Some(FileFailure::Picture(ImageFailure::Failed))
            );
        }
        // The same picture again is the same file.
        let again = spool.image_file(session, "small-9");
        let first = spool.image_file(session, "small-0");
        assert_eq!(again.map(|file| file.path), first.map(|file| file.path));
        // Bytes through the pipe are unchanged.
        assert!(image("small-0").is_ok_and(|data| data.media_type == "image/png"));
        // The spool takes its folders with it.
        let folder = dir.path().join("feed-images").join(session);
        assert!(folder.is_dir());
        drop(spool);
        assert!(!folder.exists(), "the session's folder is left behind");
    }
}

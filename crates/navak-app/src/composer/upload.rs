//! What becomes of a file, a picture or a long text before it goes to the
//! engine as an attachment (`attachments.put`). Blocking work for a
//! background thread; nothing here knows GPUI or the connection.
//!
//! - A file from disk (dropped or pasted from Explorer) is only looked at:
//!   it must be on a local drive (no share, no `\\?\` or `\\.\` path, no
//!   device name: refused before any lookup), a regular file (no folder, no
//!   link), within [`MAX_FILE_BYTES`]. The engine copies it itself by path,
//!   and checks the same again. A picture over [`MAX_IMAGE_BYTES`], or a BMP
//!   (the engine sends only PNG, JPEG, GIF and WebP as pictures), is read
//!   and made smaller here instead: opened as the file itself, never a
//!   link's target, checked again once open, and read only up to its limit.
//! - A picture from the clipboard comes as bytes (often a BMP of the screen):
//!   it is decoded, its longest side brought down to [`MAX_SIDE`], and
//!   encoded as PNG, or as JPEG when the PNG is still too large. A JPEG or
//!   PNG is scaled while it decodes; any other picture is decoded whole only
//!   within [`SHRINK_WORKING_BYTES`].
//! - A pasted text of [`LONG_PASTE_BYTES`] or more becomes a text file: in
//!   the field it would cost every frame, and the agent reads a file better.
//!
//! Every path is data from outside: it is read only after the checks, and
//! nothing about it reaches the log.

use std::io::Cursor;
use std::path::Path;

use image::buffer::ConvertBuffer as _;
use image::{ImageFormat, ImageReader, RgbImage, RgbaImage};

use super::attach::{AttachmentKind, Refusal};

/// The most a file may have: the engine's limit.
pub const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// The most a picture may have: what the engine sends in one block.
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
/// The longest side a picture keeps: what newer models take at full size.
pub const MAX_SIDE: u32 = 2576;
/// Pixels a picture may declare before it is decoded at all: 400 MB of
/// RGBA would be too much for the window.
pub const MAX_PIXELS: u64 = 40_000_000;
/// The largest raster making a picture smaller may hold at once: the
/// window's memory budget leaves no room for a full-size decode.
pub const SHRINK_WORKING_BYTES: usize = 48 * 1024 * 1024;
/// A paste this long becomes an attachment instead of text in the field.
pub const LONG_PASTE_BYTES: usize = 64 * 1024;

/// What is to be attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A file on disk.
    Path(std::path::PathBuf),
    /// A picture's bytes, from the clipboard.
    Image(Vec<u8>),
    /// A long text, from the clipboard.
    Text(String),
}

/// What goes to the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Payload {
    /// The engine copies the file at this absolute path.
    Path(String),
    /// The bytes themselves, sent in pieces.
    Bytes(Vec<u8>),
}

/// A source ready to upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    /// The file name the engine keeps.
    pub name: String,
    /// Picture or file.
    pub kind: AttachmentKind,
    /// Bytes that go.
    pub bytes: u64,
    /// The file or its bytes.
    pub payload: Payload,
}

/// The kind a file name suggests: a picture by its extension.
fn image_format(name: &str) -> Option<ImageFormat> {
    let extension = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::WebP),
        "bmp" => Some(ImageFormat::Bmp),
        _ => None,
    }
}

/// Makes `source` ready to upload; `n` numbers names of pasted things.
/// Blocks: meant for a background thread.
pub fn prepare(source: Source, n: u64) -> Result<Prepared, Refusal> {
    match source {
        Source::Path(path) => prepare_path(&path),
        Source::Image(bytes) => {
            let bytes = shrink(&bytes)?;
            Ok(picture(format!("pasted-{n}"), bytes))
        }
        Source::Text(text) => {
            let bytes = text.into_bytes();
            if bytes.len() as u64 > MAX_FILE_BYTES {
                return Err(Refusal::TooLarge);
            }
            Ok(Prepared {
                name: format!("pasted-{n}.txt"),
                kind: AttachmentKind::File,
                bytes: bytes.len() as u64,
                payload: Payload::Bytes(bytes),
            })
        }
    }
}

/// A picture's bytes under `stem` with the extension of their format.
fn picture(stem: String, bytes: Vec<u8>) -> Prepared {
    let extension = match image::guess_format(&bytes) {
        Ok(ImageFormat::Jpeg) => "jpg",
        _ => "png",
    };
    Prepared {
        name: format!("{stem}.{extension}"),
        kind: AttachmentKind::Image,
        bytes: bytes.len() as u64,
        payload: Payload::Bytes(bytes),
    }
}

/// `FILE_ATTRIBUTE_REPARSE_POINT`: a link or another redirection.
const REPARSE_POINT: u32 = 0x400;
/// `FILE_FLAG_OPEN_REPARSE_POINT`: open a link itself rather than its target.
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// A path the window may look at: an absolute path on a local drive
/// (`C:\…`), as the engine takes. A network share, `\\?\` and `\\.\` paths
/// and device names are refused before anything touches the file system:
/// even a lookup of a share reaches another machine.
fn importable(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let on_drive = matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    );
    on_drive
        && path.is_absolute()
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| !is_device_name(name))
}

/// Windows names that open a device instead of a file, whatever follows
/// them: `CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9` and the
/// superscript digits Windows also takes there.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = upper.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let rest: Vec<char> = chars.collect();
    (prefix == "COM" || prefix == "LPT")
        && rest.len() == 1
        && (rest[0].is_ascii_digit() || matches!(rest[0], '\u{b9}' | '\u{b2}' | '\u{b3}'))
}

/// Opens `path` for reading as the file it names, never a link's target,
/// and checks the opened file is still a plain one.
fn open_plain(path: &Path) -> Result<std::fs::File, Refusal> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| Refusal::NotFound)?;
    let opened = file.metadata().map_err(|_| Refusal::NotFound)?;
    if !opened.is_file() || opened.file_attributes() & REPARSE_POINT != 0 {
        return Err(Refusal::Unsupported);
    }
    if opened.len() > MAX_FILE_BYTES {
        return Err(Refusal::TooLarge);
    }
    Ok(file)
}

fn prepare_path(path: &Path) -> Result<Prepared, Refusal> {
    use std::os::windows::fs::MetadataExt as _;
    if !importable(path) {
        return Err(Refusal::Unsupported);
    }
    // The link itself, not what it points to: a link may lead anywhere.
    let meta = std::fs::symlink_metadata(path).map_err(|_| Refusal::NotFound)?;
    if !meta.file_type().is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(Refusal::Unsupported);
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(Refusal::Unsupported)?
        .to_owned();
    let bytes = meta.len();
    let format = image_format(&name);
    let as_is = match format {
        None => bytes <= MAX_FILE_BYTES,
        Some(ImageFormat::Bmp) => false,
        Some(_) => bytes <= MAX_IMAGE_BYTES,
    };
    if as_is {
        let path = path.to_str().ok_or(Refusal::Unsupported)?.to_owned();
        let kind = if format.is_some() {
            AttachmentKind::Image
        } else {
            AttachmentKind::File
        };
        return Ok(Prepared {
            name,
            kind,
            bytes,
            payload: Payload::Path(path),
        });
    }
    if format.is_none() || bytes > MAX_FILE_BYTES {
        return Err(Refusal::TooLarge);
    }
    // The window reads this one itself, so it checks what it opened, as the
    // engine does for a path: the file may have been swapped for a link
    // since it was looked at, or grown.
    let file = open_plain(path)?;
    let read = read_limited(file, MAX_FILE_BYTES).ok_or(Refusal::TooLarge)?;
    let smaller = shrink(&read)?;
    let stem = Path::new(&name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("picture")
        .to_owned();
    Ok(picture(stem, smaller))
}

/// Reads `reader` to its end when it holds at most `cap` bytes; `None`
/// when it holds more or cannot be read.
pub fn read_limited(reader: impl std::io::Read, cap: u64) -> Option<Vec<u8>> {
    use std::io::Read as _;
    // One byte past the cap tells a file that grew since it was looked at
    // without reading the rest of it.
    let mut bytes = Vec::new();
    reader
        .take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

/// A picture as PNG (or JPEG) within [`MAX_SIDE`] and [`MAX_IMAGE_BYTES`].
pub fn shrink(bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    shrink_measured(bytes).map(|(bytes, _)| bytes)
}

/// [`shrink`], with the largest raster it held at once, in bytes.
pub fn shrink_measured(bytes: &[u8]) -> Result<(Vec<u8>, usize), Refusal> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| Refusal::Unsupported)?;
    let format = reader.format().ok_or(Refusal::Unsupported)?;
    // The header first: a crafted size never gets a buffer.
    let (width, height) = ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|_| Refusal::Unsupported)?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(Refusal::TooLarge);
    }
    let fits = width.max(height) <= MAX_SIDE;
    let sendable = matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    );
    if fits && sendable && bytes.len() as u64 <= MAX_IMAGE_BYTES {
        return Ok((bytes.to_vec(), 0));
    }
    let (mut image, mut peak) = match format {
        // Scaled while decoding, without the full raster: a photo of tens of
        // megapixels would not fit the window's memory decoded whole.
        ImageFormat::Jpeg | ImageFormat::Png => {
            let decoded = crate::media::decode::scale_bytes(bytes, MAX_SIDE, MAX_SIDE).map_err(
                |failure| match failure {
                    crate::media::ImageFailure::TooLarge => Refusal::TooLarge,
                    _ => Refusal::Unsupported,
                },
            )?;
            let mut rgba = decoded.bgra;
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            let image = RgbaImage::from_raw(decoded.width, decoded.height, rgba)
                .ok_or(Refusal::Unsupported)?;
            (image, decoded.peak_raster)
        }
        // Decoded whole, then made RGBA: both rasters must fit together.
        _ => {
            if u64::from(width) * u64::from(height) * 8 > SHRINK_WORKING_BYTES as u64 {
                return Err(Refusal::TooLarge);
            }
            let decoded = reader.decode().map_err(|_| Refusal::Unsupported)?;
            let raster = decoded.as_bytes().len();
            let rgba = decoded.into_rgba8();
            let peak = raster + rgba.as_raw().len();
            let side = rgba.width().max(rgba.height()).min(MAX_SIDE);
            (smaller(&rgba, side), peak)
        }
    };
    let mut side = image.width().max(image.height());
    loop {
        let png = encode(&image, ImageFormat::Png)?;
        if png.len() as u64 <= MAX_IMAGE_BYTES {
            return Ok((png, peak));
        }
        let rgb: RgbImage = image.convert();
        peak = peak.max(image.as_raw().len() + rgb.as_raw().len());
        let jpeg = encode(&rgb, ImageFormat::Jpeg)?;
        drop(rgb);
        if jpeg.len() as u64 <= MAX_IMAGE_BYTES {
            return Ok((jpeg, peak));
        }
        if side <= 256 {
            return Err(Refusal::TooLarge);
        }
        side = side * 3 / 4;
        let next = smaller(&image, side);
        peak = peak.max(image.as_raw().len() + next.as_raw().len());
        image = next;
    }
}

/// `image` with its longest side at most `side`, by averaging areas: no
/// raster of floats as large as the source, as a filtered resize makes.
fn smaller(image: &RgbaImage, side: u32) -> RgbaImage {
    let (width, height) = image.dimensions();
    let longest = width.max(height);
    if longest <= side {
        return image.clone();
    }
    let fit = |n: u32| ((u64::from(n) * u64::from(side) / u64::from(longest)) as u32).max(1);
    image::imageops::thumbnail(image, fit(width), fit(height))
}

fn encode<P>(
    image: &image::ImageBuffer<P, Vec<P::Subpixel>>,
    format: ImageFormat,
) -> Result<Vec<u8>, Refusal>
where
    P: image::Pixel + image::PixelWithColorType,
    [P::Subpixel]: image::EncodableLayout,
{
    let mut out = Cursor::new(Vec::new());
    image
        .write_to(&mut out, format)
        .map_err(|_| Refusal::Failed)?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, GenericImageView as _};

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([(x % 251) as u8, (y % 241) as u8, ((x ^ y) % 239) as u8, 255])
        });
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(image)
            .write_to(&mut out, ImageFormat::Png)
            .expect("png");
        out.into_inner()
    }

    fn bmp(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([10, 200, 30]));
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(image)
            .write_to(&mut out, ImageFormat::Bmp)
            .expect("bmp");
        out.into_inner()
    }

    #[test]
    fn a_screen_as_bmp_becomes_a_png_within_the_limits() {
        let prepared = prepare(Source::Image(bmp(3000, 2000)), 1).expect("prepared");
        assert_eq!(prepared.kind, AttachmentKind::Image);
        assert!(prepared.name.starts_with("pasted-1."), "{}", prepared.name);
        let Payload::Bytes(bytes) = &prepared.payload else {
            panic!("bytes");
        };
        assert!(bytes.len() as u64 <= MAX_IMAGE_BYTES);
        let (w, h) = image::load_from_memory(bytes)
            .expect("decodes")
            .dimensions();
        assert_eq!(w.max(h), MAX_SIDE);
    }

    #[test]
    fn a_small_png_goes_as_it_is() {
        let original = png(64, 48);
        assert_eq!(shrink(&original), Ok(original));
    }

    #[test]
    fn a_noisy_picture_too_large_as_png_still_fits() {
        let noisy = png(2576, 2576);
        let small = shrink(&noisy).expect("fits");
        assert!(small.len() as u64 <= MAX_IMAGE_BYTES, "{}", small.len());
    }

    #[test]
    fn not_a_picture_and_a_crafted_size_are_refused() {
        assert_eq!(shrink(b"plain text"), Err(Refusal::Unsupported));
        // A BMP header that claims 100000 x 100000 pixels (no checksum to
        // keep right, unlike PNG).
        let mut header = bmp(1, 1);
        header[18..22].copy_from_slice(&100_000i32.to_le_bytes());
        header[22..26].copy_from_slice(&100_000i32.to_le_bytes());
        // Refused before any pixel buffer, whichever check says so first:
        // ours (`MAX_PIXELS`) or the decoder's own limits.
        assert!(matches!(
            shrink(&header),
            Err(Refusal::TooLarge | Refusal::Unsupported)
        ));
    }

    #[test]
    fn a_file_goes_by_path_and_a_folder_a_missing_file_a_large_one_do_not() {
        let dir = tempfile::tempdir().expect("temp");
        let file = dir.path().join("отчёт.txt");
        std::fs::write(&file, b"data").expect("write");
        let prepared = prepare(Source::Path(file.clone()), 1).expect("file");
        assert_eq!(prepared.name, "отчёт.txt");
        assert_eq!(prepared.kind, AttachmentKind::File);
        assert_eq!(
            prepared.payload,
            Payload::Path(file.to_string_lossy().into_owned())
        );
        assert_eq!(
            prepare(Source::Path(dir.path().to_owned()), 1),
            Err(Refusal::Unsupported)
        );
        assert_eq!(
            prepare(Source::Path(dir.path().join("нет.txt")), 1),
            Err(Refusal::NotFound)
        );
        let big = dir.path().join("big.bin");
        let handle = std::fs::File::create(&big).expect("create");
        handle.set_len(MAX_FILE_BYTES + 1).expect("grow");
        drop(handle);
        assert_eq!(prepare(Source::Path(big), 1), Err(Refusal::TooLarge));
    }

    #[test]
    fn a_picture_file_too_large_to_send_is_made_smaller() {
        let dir = tempfile::tempdir().expect("temp");
        let file = dir.path().join("screen.bmp");
        std::fs::write(&file, bmp(1200, 800)).expect("write");
        let prepared = prepare(Source::Path(file), 1).expect("picture");
        assert_eq!(prepared.kind, AttachmentKind::Image);
        assert_eq!(prepared.name, "screen.png");
        assert!(matches!(prepared.payload, Payload::Bytes(_)));
    }

    #[test]
    fn paths_off_a_local_drive_are_refused_before_any_lookup() {
        let dir = tempfile::tempdir().expect("temp");
        let file = dir.path().join("screen.bmp");
        std::fs::write(&file, bmp(1200, 800)).expect("write");
        let verbatim = format!(r"\\?\{}", file.display());
        for path in [
            r"\\127.0.0.1\navak-no-such-share\screen.bmp",
            verbatim.as_str(),
            r"\\.\pipe\screen.bmp",
            r"screen.bmp",
            r"C:\NUL",
            r"C:\folder\COM1.bmp",
        ] {
            assert_eq!(
                prepare(Source::Path(path.into()), 1),
                Err(Refusal::Unsupported),
                "{path}"
            );
        }
    }

    /// A reader that keeps giving bytes, and counts them.
    struct Endless {
        given: u64,
        stop: u64,
    }

    impl std::io::Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = (buf.len() as u64).min(self.stop - self.given) as usize;
            buf[..n].fill(b'x');
            self.given += n as u64;
            Ok(n)
        }
    }

    #[test]
    fn a_read_stops_one_byte_past_its_cap() {
        let cap = 1024 * 1024;
        let mut source = Endless {
            given: 0,
            stop: 3 * cap,
        };
        assert_eq!(read_limited(&mut source, cap).map(|b| b.len()), None);
        assert!(
            source.given <= cap + 1,
            "{} bytes read for a cap of {cap}",
            source.given
        );
        let mut small = Endless {
            given: 0,
            stop: cap,
        };
        assert_eq!(
            read_limited(&mut small, cap).map(|b| b.len()),
            Some(cap as usize)
        );
    }

    /// A PNG of `width`×`height` in one colour, written row by row so the
    /// test never holds its raster.
    fn flat_png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().expect("header");
        let mut stream = writer.stream_writer().expect("stream");
        let row: Vec<u8> = [40u8, 120, 200, 255].repeat(width as usize);
        for _ in 0..height {
            std::io::Write::write_all(&mut stream, &row).expect("row");
        }
        stream.finish().expect("finish");
        drop(writer);
        out
    }

    #[test]
    fn a_large_picture_is_made_smaller_within_working_memory() {
        let picture = flat_png(8000, 5000);
        let (smaller, peak) = shrink_measured(&picture).expect("made smaller");
        assert!(
            peak <= SHRINK_WORKING_BYTES,
            "making the picture smaller held a raster of {peak} bytes"
        );
        let (w, h) = image::load_from_memory(&smaller)
            .expect("decodes")
            .dimensions();
        assert!(w.max(h) <= MAX_SIDE, "{w}x{h}");
    }

    #[test]
    fn a_long_paste_becomes_a_text_file() {
        let text = "строка\n".repeat(LONG_PASTE_BYTES / 7 + 1);
        let prepared = prepare(Source::Text(text.clone()), 3).expect("text");
        assert_eq!(prepared.name, "pasted-3.txt");
        assert_eq!(prepared.kind, AttachmentKind::File);
        assert_eq!(prepared.payload, Payload::Bytes(text.into_bytes()));
    }
}

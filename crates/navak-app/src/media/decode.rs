//! Turning a picture's bytes into a small BGRA copy without ever holding
//! the full raster of a large one.
//!
//! - JPEG: `jpeg-decoder` scales while it decodes (its IDCT gives 1/2,
//!   1/4 or 1/8 of the size), so a 12-megapixel photo for a 320×240
//!   thumbnail comes out at 500×375. A progressive JPEG keeps coefficients
//!   for the whole picture, so it is decoded only up to [`FULL_PIXELS`].
//! - PNG: read row by row with `png` and averaged into the smaller size on
//!   the way, everything it holds within [`PNG_WORKING_BYTES`]; an
//!   interlaced PNG too large for [`FULL_PIXELS`] is refused.
//! - GIF (first frame) and WebP: decoded whole by `image`, up to
//!   [`FULL_PIXELS`].
//!
//! Every size is read from the header before any pixel buffer is made; a
//! picture past the limits is [`ImageFailure::TooLarge`].
//!
//! The input is any seekable reader: bytes in memory ([`scale_bytes`]) or a
//! file read as it is decoded ([`scale_reader`]), so a picture on disk
//! never sits in memory whole.

use std::io::{BufRead, Cursor, Read, Seek, SeekFrom};

use image::{ImageFormat, ImageReader, RgbaImage};

use super::ImageFailure;

/// Pixels of a picture decoded whole (GIF, WebP, interlaced PNG): 16 MB as
/// RGBA at most.
pub const FULL_PIXELS: u64 = 4_000_000;
/// Pixels of a JPEG or PNG that is scaled on the way in. The engine sends
/// at most 5 MiB of bytes, so this only stops a crafted header.
pub const SCALED_PIXELS: u64 = 100_000_000;
/// Bytes of the JPEG decoder's output at most.
pub const JPEG_BUFFER_BYTES: usize = 24 << 20;
/// Bytes a PNG read row by row may hold at once: the decoder's rows, the
/// sums of one output row and the scaled raster. Checked from the header
/// before the decoder exists, and given to it as its own limit.
pub const PNG_WORKING_BYTES: usize = 32 << 20;

/// A picture decoded and scaled down, in BGRA.
#[derive(Debug)]
pub struct Decoded {
    /// Width of the copy.
    pub width: u32,
    /// Height of the copy.
    pub height: u32,
    /// The pixels, four bytes each.
    pub bgra: Vec<u8>,
    /// The largest raster the decoding held at once, in bytes: for tests
    /// and measurements.
    pub peak_raster: usize,
}

/// Decodes `bytes` and scales the picture to fit `max_w`×`max_h` physical
/// pixels, keeping its proportions; a smaller picture keeps its size.
pub fn scale_bytes(bytes: &[u8], max_w: u32, max_h: u32) -> Result<Decoded, ImageFailure> {
    scale_reader(Cursor::new(bytes), max_w, max_h)
}

/// As [`scale_bytes`], reading the picture from `input` as it decodes. The
/// format comes from the first bytes, whatever the source calls it.
pub fn scale_reader<R: BufRead + Seek>(
    mut input: R,
    max_w: u32,
    max_h: u32,
) -> Result<Decoded, ImageFailure> {
    let (max_w, max_h) = (max_w.max(1), max_h.max(1));
    let head = read_head(&mut input)?;
    let format = image::guess_format(&head).map_err(|_| ImageFailure::Unsupported)?;
    // A decoder that panics on a crafted file must not take the worker
    // down with it; the reader is dropped with whatever it held.
    let decoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match format {
        ImageFormat::Jpeg => jpeg(&mut input, max_w, max_h),
        ImageFormat::Png => png(&mut input, &head, max_w, max_h),
        ImageFormat::Gif | ImageFormat::WebP => whole(&mut input, format, max_w, max_h),
        _ => Err(ImageFailure::Unsupported),
    }));
    decoded.unwrap_or(Err(ImageFailure::Broken))
}

/// Bytes at the start of a picture that tell its format and, for a PNG,
/// its size; the reader is put back at the start.
const HEAD: usize = 32;

fn read_head<R: Read + Seek>(input: &mut R) -> Result<Vec<u8>, ImageFailure> {
    let mut head = Vec::with_capacity(HEAD);
    input
        .by_ref()
        .take(HEAD as u64)
        .read_to_end(&mut head)
        .map_err(|_| ImageFailure::Broken)?;
    input
        .seek(SeekFrom::Start(0))
        .map_err(|_| ImageFailure::Broken)?;
    Ok(head)
}

fn jpeg<R: BufRead>(input: R, max_w: u32, max_h: u32) -> Result<Decoded, ImageFailure> {
    let mut decoder = jpeg_decoder::Decoder::new(input);
    decoder.set_max_decoding_buffer_size(JPEG_BUFFER_BYTES);
    decoder.read_info().map_err(|_| ImageFailure::Broken)?;
    let info = decoder.info().ok_or(ImageFailure::Broken)?;
    let pixels = u64::from(info.width) * u64::from(info.height);
    // A progressive JPEG keeps its coefficients for the whole picture,
    // whatever the output size: about three bytes a pixel.
    let progressive = info.coding_process == jpeg_decoder::CodingProcess::DctProgressive;
    if pixels > SCALED_PIXELS || (progressive && pixels > FULL_PIXELS) {
        return Err(ImageFailure::TooLarge);
    }
    let fit = |side: u32| u16::try_from(side).unwrap_or(u16::MAX);
    let (w, h) = decoder
        .scale(fit(max_w), fit(max_h))
        .map_err(|_| ImageFailure::Broken)?;
    let pixels = decoder.decode().map_err(|error| match error {
        jpeg_decoder::Error::Unsupported(_) => ImageFailure::Unsupported,
        jpeg_decoder::Error::Format(text) if text.contains("maximum allowed size") => {
            ImageFailure::TooLarge
        }
        _ => ImageFailure::Broken,
    })?;
    let info = decoder.info().ok_or(ImageFailure::Broken)?;
    let (w, h) = (u32::from(w), u32::from(h));
    let peak = pixels.len();
    let rgba = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => expand(&pixels, 3, |p| [p[0], p[1], p[2], 255]),
        jpeg_decoder::PixelFormat::L8 => expand(&pixels, 1, |p| [p[0], p[0], p[0], 255]),
        jpeg_decoder::PixelFormat::L16 => expand(&pixels, 2, |p| [p[0], p[0], p[0], 255]),
        jpeg_decoder::PixelFormat::CMYK32 => expand(&pixels, 4, |p| {
            // Adobe's inverted CMYK, as most JPEG writers store it.
            let k = u16::from(p[3]);
            let channel = |c: u8| (u16::from(c) * k / 255) as u8;
            [channel(p[0]), channel(p[1]), channel(p[2]), 255]
        }),
    };
    drop(pixels);
    let image = RgbaImage::from_raw(w, h, rgba).ok_or(ImageFailure::Broken)?;
    Ok(finish(image, max_w, max_h, peak))
}

fn expand(pixels: &[u8], size: usize, to_rgba: impl Fn(&[u8]) -> [u8; 4]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(pixels.len() / size * 4);
    for pixel in pixels.chunks_exact(size) {
        rgba.extend_from_slice(&to_rgba(pixel));
    }
    rgba
}

fn png<R: BufRead + Seek>(
    mut input: R,
    head: &[u8],
    max_w: u32,
    max_h: u32,
) -> Result<Decoded, ImageFailure> {
    // The size sits at a fixed place of the first chunk: refuse a huge
    // picture before the decoder reads anything else.
    let side = |at: usize| {
        head.get(at..at + 4)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map(u32::from_be_bytes)
    };
    if head.get(12..16) == Some(b"IHDR".as_slice())
        && let (Some(w), Some(h)) = (side(16), side(20))
        && (u64::from(w) * u64::from(h) > SCALED_PIXELS
            || png_working_set(w, h, max_w, max_h) > PNG_WORKING_BYTES as u64)
    {
        return Err(ImageFailure::TooLarge);
    }
    // The rows are read one at a time; the crate's own buffers stay within
    // the same working set.
    let limits = png::Limits {
        bytes: PNG_WORKING_BYTES,
    };
    let mut decoder = png::Decoder::new_with_limits(&mut input, limits);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|error| match error {
        png::DecodingError::LimitsExceeded => ImageFailure::TooLarge,
        _ => ImageFailure::Broken,
    })?;
    let (w, h, interlaced) = {
        let info = reader.info();
        (info.width, info.height, info.interlaced)
    };
    let pixels = u64::from(w) * u64::from(h);
    if pixels > SCALED_PIXELS
        || (interlaced && pixels > FULL_PIXELS)
        || (!interlaced && png_working_set(w, h, max_w, max_h) > PNG_WORKING_BYTES as u64)
    {
        return Err(ImageFailure::TooLarge);
    }
    if interlaced {
        drop(reader);
        input
            .seek(SeekFrom::Start(0))
            .map_err(|_| ImageFailure::Broken)?;
        return whole(input, ImageFormat::Png, max_w, max_h);
    }
    let channels = match reader.output_color_type().0 {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err(ImageFailure::Unsupported),
    };
    let factor = block_factor(w, h, max_w, max_h);
    let (out_w, out_h) = (w.div_ceil(factor), h.div_ceil(factor));
    let mut sums = vec![0u32; out_w as usize * 4];
    let mut counts = vec![0u32; out_w as usize];
    let mut rgba = Vec::with_capacity(out_w as usize * out_h as usize * 4);
    let mut rows_in = 0;
    while let Some(row) = reader.next_row().map_err(|_| ImageFailure::Broken)? {
        for (x, pixel) in row.data().chunks_exact(channels).enumerate() {
            let at = x / factor as usize;
            let [r, g, b, a] = match channels {
                1 => [pixel[0], pixel[0], pixel[0], 255],
                2 => [pixel[0], pixel[0], pixel[0], pixel[1]],
                3 => [pixel[0], pixel[1], pixel[2], 255],
                _ => [pixel[0], pixel[1], pixel[2], pixel[3]],
            };
            for (sum, value) in sums[at * 4..at * 4 + 4].iter_mut().zip([r, g, b, a]) {
                *sum += u32::from(value);
            }
            counts[at] += 1;
        }
        rows_in += 1;
        if rows_in == factor {
            flush(&mut sums, &mut counts, &mut rgba);
            rows_in = 0;
        }
    }
    if rows_in > 0 {
        flush(&mut sums, &mut counts, &mut rgba);
    }
    let height = (rgba.len() / (out_w as usize * 4)) as u32;
    let peak = rgba.capacity();
    let image = RgbaImage::from_raw(out_w, height, rgba).ok_or(ImageFailure::Broken)?;
    Ok(finish(image, max_w, max_h, peak))
}

/// Whole source rows and columns per output pixel. The side that needs the
/// most shrinking sets it, so both sides come out at most twice the box
/// and `finish` takes them the rest of the way; the other side's ratio
/// would keep, say, a panorama's full width.
fn block_factor(w: u32, h: u32, max_w: u32, max_h: u32) -> u32 {
    (w / max_w.max(1)).max(h / max_h.max(1)).max(1)
}

/// Bytes a row-by-row PNG decode of `w`×`h` into `max_w`×`max_h` holds at
/// once, at most: the decoder's current and previous rows and its output
/// row (eight bytes a pixel before 16-bit samples are stripped), the sums
/// and counts of one output row and the scaled raster.
fn png_working_set(w: u32, h: u32, max_w: u32, max_h: u32) -> u64 {
    let factor = block_factor(w, h, max_w, max_h);
    let (out_w, out_h) = (u64::from(w.div_ceil(factor)), u64::from(h.div_ceil(factor)));
    let row = u64::from(w) * 8 + 1;
    3 * row + out_w * 20 + out_w * out_h * 4
}

/// Ends an output row: the averages of what was summed.
fn flush(sums: &mut [u32], counts: &mut [u32], rgba: &mut Vec<u8>) {
    for (pixel, count) in sums
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(counts.iter_mut())
    {
        let n = (*count).max(1);
        rgba.extend(pixel.iter().map(|sum| (sum / n) as u8));
        pixel.fill(0);
        *count = 0;
    }
}

fn whole<R: BufRead + Seek>(
    mut input: R,
    format: ImageFormat,
    max_w: u32,
    max_h: u32,
) -> Result<Decoded, ImageFailure> {
    let (w, h) = ImageReader::with_format(&mut input, format)
        .into_dimensions()
        .map_err(|_| ImageFailure::Broken)?;
    if u64::from(w) * u64::from(h) > FULL_PIXELS {
        return Err(ImageFailure::TooLarge);
    }
    input
        .seek(SeekFrom::Start(0))
        .map_err(|_| ImageFailure::Broken)?;
    let picture = ImageReader::with_format(input, format)
        .decode()
        .map_err(|_| ImageFailure::Broken)?;
    let peak = picture.as_bytes().len();
    Ok(finish(picture.into_rgba8(), max_w, max_h, peak))
}

/// Scales `image` to fit, keeps proportions, and turns it into BGRA.
fn finish(image: RgbaImage, max_w: u32, max_h: u32, peak: usize) -> Decoded {
    let image = if image.width() > max_w || image.height() > max_h {
        image::DynamicImage::ImageRgba8(image)
            .thumbnail(max_w, max_h)
            .into_rgba8()
    } else {
        image
    };
    let mut bgra = image;
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let peak = peak.max(bgra.as_raw().len());
    Decoded {
        width: bgra.width(),
        height: bgra.height(),
        bgra: bgra.into_raw(),
        peak_raster: peak,
    }
}

//! Export the ordered still PNGs of a manually recorded local preview.
use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;

const MIB: usize = 1024 * 1024;
/// Maximum number of captured actions in one recording.
pub const MAX_FRAMES: usize = 60;
/// Maximum encoded PNG size for one action.
pub const MAX_PNG_BYTES: usize = 8 * MIB;
/// Maximum total encoded PNG bytes supplied to the exporter.
pub const MAX_INPUT_BYTES: usize = 64 * MIB;
/// Maximum size of a published GIF, including its trailer.
pub const MAX_GIF_BYTES: usize = 16 * MIB;
/// Maximum width or height of one PNG.
pub const MAX_EDGE: u32 = 4096;
/// Maximum decoded pixel count per PNG.
pub const MAX_FRAME_PIXELS: u64 = 4 * 1024 * 1024;
/// Maximum decoded pixels across the entire recording.
pub const MAX_TOTAL_PIXELS: u64 = 48 * 1024 * 1024;

const FRAME_DELAY_CS: u16 = 50;

/// Why a preview recording could not be written.
#[derive(Debug, Error)]
pub enum RecordingError {
    /// A frame or the sequence does not satisfy the recording limits.
    #[error("{0}")]
    Invalid(&'static str),
    /// A PNG was unreadable.
    #[error("invalid preview PNG")]
    Png(#[from] png::DecodingError),
    /// The encoder could not produce a complete GIF within its byte budget.
    #[error("could not encode the preview GIF")]
    Gif(#[from] gif::EncodingError),
    /// The destination could not be opened or the file could not be published.
    #[error("could not save the preview GIF")]
    File(#[from] io::Error),
}

/// Save a complete looping GIF from the supplied PNG frames, in capture order, at 500 ms
/// per frame. Alpha is composited over white before palette quantization. Run on a worker.
/// The engine supplies the existing session-owned private directory and obtains the new path.
/// Neither a filename nor a source path is taken from the recorded page.
pub fn save_gif(
    session_dir: &Path,
    frames: &[impl AsRef<[u8]>],
) -> Result<PathBuf, RecordingError> {
    let gif = encode(frames, MAX_GIF_BYTES)?;
    Ok(crate::store::PendingGif::stage(session_dir, gif, false)?.publish()?)
}

/// Encoded, flushed staging file. Dropping it cancels the export.
pub struct PreparedGif(crate::store::PendingGif);

impl PreparedGif {
    /// Prepare the recording on a blocking worker. The engine supplies its own absolute
    /// session directory, which is created under pinned, checked parents as needed.
    pub fn stage_while<P: AsRef<[u8]>>(
        session_dir: &Path,
        frames: impl AsRef<[P]>,
        current: impl Fn() -> bool,
    ) -> Result<Self, RecordingError> {
        let gif = encode_while(frames.as_ref(), MAX_GIF_BYTES, &current)?;
        drop(frames);
        if !current() {
            return Err(RecordingError::Invalid("recording cancelled"));
        }
        Ok(Self(crate::store::PendingGif::stage(
            session_dir,
            gif,
            true,
        )?))
    }
    /// Atomically publish after the caller has reacquired its owner and session guards.
    pub fn publish(self) -> Result<PathBuf, RecordingError> {
        Ok(self.0.publish()?)
    }
}

fn decoder(bytes: &[u8]) -> png::Decoder<Cursor<&[u8]>> {
    let mut decoder =
        png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: 16 * MIB });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    decoder
}

fn encode(frames: &[impl AsRef<[u8]>], limit: usize) -> Result<Vec<u8>, RecordingError> {
    encode_while(frames, limit, &|| true)
}

fn encode_while(
    frames: &[impl AsRef<[u8]>],
    limit: usize,
    current: &impl Fn() -> bool,
) -> Result<Vec<u8>, RecordingError> {
    use RecordingError::Invalid;
    if frames.is_empty() || frames.len() > MAX_FRAMES {
        return Err(Invalid("invalid preview frame count"));
    }
    let frames: Vec<&[u8]> = frames.iter().map(AsRef::as_ref).collect();
    let mut bytes = 0;
    for frame in &frames {
        if frame.len() > MAX_PNG_BYTES {
            return Err(Invalid("preview PNG is too large"));
        }
        bytes += frame.len();
        if bytes > MAX_INPUT_BYTES {
            return Err(Invalid("preview PNG sequence is too large"));
        }
    }

    // IHDR alone suffices for these checks. Check *all* frames before decoding any pixels.
    let mut size = None;
    for frame in &frames {
        let mut png = decoder(frame);
        let header = png.read_header_info()?;
        let (w, h) = (header.width, header.height);
        let pixels = u64::from(w) * u64::from(h);
        if w == 0 || h == 0 || w > MAX_EDGE || h > MAX_EDGE || pixels > MAX_FRAME_PIXELS {
            return Err(Invalid("preview PNG dimensions exceed the limit"));
        }
        if size.is_some_and(|pair| pair != (w, h)) {
            return Err(Invalid("preview frame dimensions changed"));
        }
        if pixels * frames.len() as u64 > MAX_TOTAL_PIXELS {
            return Err(Invalid("preview recording exceeds the total pixel limit"));
        }
        size = Some((w, h));
    }
    let (w, h) = size.ok_or(Invalid("missing preview frame"))?;
    let mut gif = gif::Encoder::new(
        Output {
            bytes: Vec::new(),
            limit,
        },
        w as u16,
        h as u16,
        &[],
    )?;
    gif.set_repeat(gif::Repeat::Infinite)?;
    for frame in frames {
        if !current() {
            return Err(Invalid("recording cancelled"));
        }
        let mut rgba = read_rgba(frame, w, h)?;
        if !current() {
            return Err(Invalid("recording cancelled"));
        }
        let mut image = gif::Frame::from_rgba_speed(w as u16, h as u16, &mut rgba, 15);
        image.delay = FRAME_DELAY_CS;
        gif.write_frame(&image)?;
    }
    Ok(gif.into_inner()?.bytes)
}

fn read_rgba(data: &[u8], width: u32, height: u32) -> Result<Vec<u8>, RecordingError> {
    use RecordingError::Invalid;
    let mut reader = decoder(data).read_info()?;
    if reader.info().animation_control.is_some() {
        return Err(Invalid("expected a still preview PNG"));
    }
    let rgba_bytes = width as usize * height as usize * 4;
    let n = reader
        .output_buffer_size()
        .filter(|&n| n <= rgba_bytes)
        .ok_or(Invalid("invalid PNG output size"))?;
    let mut raw = vec![0; n];
    let info = reader.next_frame(&mut raw)?;
    reader.finish()?;
    if info.width != width
        || info.height != height
        || info.buffer_size() != n
        || info.bit_depth != png::BitDepth::Eight
    {
        return Err(Invalid("unexpected preview PNG format"));
    }
    let mut rgba = if info.color_type == png::ColorType::Rgba {
        raw
    } else {
        let mut out = Vec::with_capacity(rgba_bytes);
        for sample in raw.chunks_exact(info.color_type.samples()) {
            let value = match *sample {
                [gray] => [gray, gray, gray, 255],
                [gray, a] => [gray, gray, gray, a],
                [r, g, b] => [r, g, b, 255],
                _ => return Err(Invalid("unexpected PNG channels")),
            };
            out.extend_from_slice(&value);
        }
        out
    };
    for p in rgba.as_chunks_mut::<4>().0 {
        let alpha = u16::from(p[3]);
        if alpha != 255 {
            for c in &mut p[..3] {
                *c = ((u16::from(*c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
            }
            p[3] = 255;
        }
    }
    Ok(rgba)
}

struct Output {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.limit - self.bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "preview GIF exceeds the size limit",
            ));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;

//! Bounded RIFF/WAVE input for the explicitly selected evaluation recording.

use std::io::{Read, Seek, SeekFrom};

use navak_voice::{Captured, MAX_RECORDING_SECS};

const INVALID: &str = "invalid or unsupported WAV";
const MAX_FILE: u64 = 128 * 1024 * 1024;
const MAX_SAMPLES: u64 = 64 * 1024 * 1024 / size_of::<f32>() as u64;

struct Format {
    channels: u16,
    rate: u32,
    bytes: usize,
    float: bool,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn format(chunk: &[u8]) -> Result<Format, &'static str> {
    if chunk.len() < 16 {
        return Err(INVALID);
    }
    let channels = u16_at(chunk, 2);
    let rate = u32_at(chunk, 4);
    let bits = u16_at(chunk, 14);
    let mut tag = u16_at(chunk, 0);
    if tag == 0xfffe {
        // Extensible WAVE carries the PCM/IEEE format in its subformat GUID.
        if chunk.len() < 40
            || u16_at(chunk, 16) != 22
            || u16_at(chunk, 18) != bits
            || chunk[26..40] != [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]
        {
            return Err(INVALID);
        }
        tag = u16_at(chunk, 24);
    }
    if !matches!((tag, bits), (1, 8 | 16 | 24 | 32) | (3, 32)) || rate == 0 || channels == 0 {
        return Err(INVALID);
    }
    let bytes = bits / 8;
    let align = channels.checked_mul(bytes).ok_or(INVALID)?;
    if u16_at(chunk, 12) != align || Some(u32_at(chunk, 8)) != rate.checked_mul(u32::from(align)) {
        return Err(INVALID);
    }
    Ok(Format {
        channels,
        rate,
        bytes: bytes.into(),
        float: tag == 3,
    })
}

fn sample(raw: &[u8], float: bool) -> Result<f32, &'static str> {
    Ok(match *raw {
        [a] => (f32::from(a) - 128.0) / 128.0,
        [a, b] => f32::from(i16::from_le_bytes([a, b])) / 32768.0,
        [a, b, c] => i32::from_le_bytes([0, a, b, c]) as f32 / 2147483648.0,
        [a, b, c, d] if float => {
            let value = f32::from_le_bytes([a, b, c, d]);
            if !value.is_finite() {
                return Err(INVALID);
            }
            value
        }
        [a, b, c, d] => i32::from_le_bytes([a, b, c, d]) as f32 / 2147483648.0,
        _ => return Err(INVALID),
    })
}

pub(super) fn decode(mut input: impl Read + Seek) -> Result<Captured, &'static str> {
    let file_len = input.seek(SeekFrom::End(0)).map_err(|_| INVALID)?;
    if !(12..=MAX_FILE).contains(&file_len) {
        return Err(INVALID);
    }
    input.rewind().map_err(|_| INVALID)?;
    let mut header = [0; 12];
    input.read_exact(&mut header).map_err(|_| INVALID)?;
    if &header[..4] != b"RIFF"
        || &header[8..] != b"WAVE"
        || u64::from(u32_at(&header, 4)) + 8 != file_len
    {
        return Err(INVALID);
    }
    let (mut fmt, mut data) = (None, None);
    let mut at = 12;
    let mut chunks = 0;
    while at < file_len {
        chunks += 1;
        if chunks > 4096 {
            return Err(INVALID);
        }
        let mut header = [0; 8];
        input.read_exact(&mut header).map_err(|_| INVALID)?;
        let size = u64::from(u32_at(&header, 4));
        let start = at + 8;
        at = start + size + size % 2;
        if at > file_len {
            return Err(INVALID);
        }
        match &header[..4] {
            b"fmt " if fmt.is_none() => {
                let mut buf = [0; 40];
                let used = size.min(buf.len() as u64) as usize;
                input.read_exact(&mut buf[..used]).map_err(|_| INVALID)?;
                fmt = Some(format(&buf[..used])?);
            }
            b"data" if data.is_none() => data = Some((start, size)),
            b"fmt " | b"data" => return Err(INVALID),
            _ => {}
        }
        input.seek(SeekFrom::Start(at)).map_err(|_| INVALID)?;
    }
    let fmt = fmt.ok_or(INVALID)?;
    let (start, size) = data.ok_or(INVALID)?;
    let align = fmt.bytes as u64 * u64::from(fmt.channels);
    let count = size / fmt.bytes as u64;
    if size == 0
        || !size.is_multiple_of(align)
        || count > MAX_SAMPLES
        || size / align > u64::from(fmt.rate) * u64::from(MAX_RECORDING_SECS)
    {
        return Err(INVALID);
    }
    input.seek(SeekFrom::Start(start)).map_err(|_| INVALID)?;
    let mut audio = Captured {
        samples: Vec::with_capacity(count as usize),
        rate: fmt.rate,
        channels: fmt.channels,
    };
    // 12 KiB is a whole number of samples for each supported encoding.
    let mut buf = [0; 12 * 1024];
    let mut remaining = size;
    while remaining > 0 {
        let used = remaining.min(buf.len() as u64) as usize;
        input.read_exact(&mut buf[..used]).map_err(|_| INVALID)?;
        for raw in buf[..used].chunks_exact(fmt.bytes) {
            audio.samples.push(sample(raw, fmt.float)?);
        }
        remaining -= used as u64;
    }
    Ok(audio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn chunk(riff: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
        riff.extend(id);
        riff.extend((payload.len() as u32).to_le_bytes());
        riff.extend(payload);
        if !payload.len().is_multiple_of(2) {
            riff.push(0);
        }
    }

    fn wave(tag: u16, bits: u16, channels: u16, rate: u32, samples: &[u8]) -> Vec<u8> {
        let align = channels * bits / 8;
        let mut fmt = tag.to_le_bytes().to_vec();
        fmt.extend(channels.to_le_bytes());
        fmt.extend(rate.to_le_bytes());
        fmt.extend((rate * u32::from(align)).to_le_bytes());
        fmt.extend(align.to_le_bytes());
        fmt.extend(bits.to_le_bytes());
        let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
        chunk(&mut bytes, b"JUNK", &[42]);
        chunk(&mut bytes, b"fmt ", &fmt);
        chunk(&mut bytes, b"data", samples);
        let len = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&len.to_le_bytes());
        bytes
    }

    #[test]
    fn stereo_pcm_and_odd_metadata_chunks_decode_in_order() {
        let bytes = wave(1, 16, 2, 48_000, &[0, 0x80, 0, 0x40, 0, 0, 0, 0xc0]);
        let audio = decode(Cursor::new(bytes)).unwrap();
        assert_eq!((audio.rate, audio.channels), (48_000, 2));
        assert_eq!(audio.samples, [-1.0, 0.5, 0.0, -0.5]);
    }

    #[test]
    fn usual_pcm_depths_and_float_keep_their_level() {
        for (tag, bits, raw) in [
            (1, 8, vec![64]),
            (1, 24, vec![0, 0, 0xc0]),
            (1, 32, vec![0, 0, 0, 0xc0]),
            (3, 32, (-0.5_f32).to_le_bytes().to_vec()),
        ] {
            let audio = decode(Cursor::new(wave(tag, bits, 1, 16000, &raw))).unwrap();
            assert_eq!(audio.samples, [-0.5]);
        }
    }

    #[test]
    fn extensible_pcm_requires_the_pcm_subtype_guid_and_valid_bits() {
        let mut fmt = [0; 40];
        fmt[..2].copy_from_slice(&0xfffe_u16.to_le_bytes());
        fmt[2..4].copy_from_slice(&1_u16.to_le_bytes());
        fmt[4..8].copy_from_slice(&16_000_u32.to_le_bytes());
        fmt[8..12].copy_from_slice(&32_000_u32.to_le_bytes());
        fmt[12..14].copy_from_slice(&2_u16.to_le_bytes());
        fmt[14..16].copy_from_slice(&16_u16.to_le_bytes());
        fmt[16..18].copy_from_slice(&22_u16.to_le_bytes());
        fmt[18..20].copy_from_slice(&16_u16.to_le_bytes());
        fmt[24..].copy_from_slice(&[
            1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71,
        ]);
        assert_eq!(format(&fmt).unwrap().bytes, 2);
        fmt[39] = 0;
        assert!(format(&fmt).is_err());
    }

    #[test]
    fn broken_unsuitable_and_overlong_files_are_rejected() {
        let mut truncated = wave(1, 16, 1, 16000, &[0, 0]);
        truncated.pop();
        let mut wrong_riff = truncated.clone();
        wrong_riff[0] = b'X';
        for bad in [
            truncated,
            wrong_riff,
            wave(1, 16, 1, 16000, &[0]),
            wave(1, 16, 1, 0, &[0, 0]),
            wave(6, 8, 1, 16000, &[0]),
            wave(3, 32, 1, 16000, &f32::NAN.to_le_bytes()),
            wave(1, 8, 1, 1, &[0; 121]),
        ] {
            assert!(decode(Cursor::new(bad)).is_err());
        }
    }
}

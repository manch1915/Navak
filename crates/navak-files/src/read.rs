//! Reading a file in pages.
//!
//! [`read`] never loads a whole file: it looks at the first [`SNIFF_BYTES`] to tell text
//! from binary and to find the encoding, then reads one page from the asked offset. Text
//! pages end on a character boundary and [`FilePage::next_offset`] says where the next one
//! starts. UTF-8 (with or without a BOM) and UTF-16 with a BOM are text; anything else,
//! including legacy code pages, is shown as binary.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::MetadataExt as _;

use crate::Error;
use crate::path::{Pinned, RelPath, Root, pin};

/// Bytes looked at to decide between text and binary.
pub const SNIFF_BYTES: usize = 8 * 1024;
/// Page size when the caller does not choose one.
pub const DEFAULT_PAGE_BYTES: usize = 256 * 1024;
/// Largest page.
pub const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;
/// Smallest page, so every page makes progress even through a four-byte character.
pub const MIN_PAGE_BYTES: usize = 16;
/// Largest file shown when the caller does not choose a limit.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// `FILE_ATTRIBUTE_REPARSE_POINT`.
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// What to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadOptions {
    /// Byte offset to start at; for text, use `0` or a [`FilePage::next_offset`].
    pub offset: u64,
    /// Bytes per page, between [`MIN_PAGE_BYTES`] and [`MAX_PAGE_BYTES`].
    pub page_bytes: usize,
    /// Files larger than this are refused with [`Error::TooLarge`].
    pub max_file_bytes: u64,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            offset: 0,
            page_bytes: DEFAULT_PAGE_BYTES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

/// The text encoding found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// UTF-8; `bom` when the file starts with one.
    Utf8 {
        /// Whether the file starts with `EF BB BF`.
        bom: bool,
    },
    /// UTF-16 little-endian, with a BOM.
    Utf16Le,
    /// UTF-16 big-endian, with a BOM.
    Utf16Be,
}

impl Encoding {
    fn bom_len(self) -> u64 {
        match self {
            Self::Utf8 { bom: true } => 3,
            Self::Utf8 { bom: false } => 0,
            Self::Utf16Le | Self::Utf16Be => 2,
        }
    }
}

/// What a page holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// Decoded text.
    Text {
        /// Encoding of the file.
        encoding: Encoding,
        /// The text of this page, BOM left out.
        text: String,
        /// Whether some bytes of this page were not valid in the encoding and were replaced
        /// with `U+FFFD`.
        lossy: bool,
    },
    /// Raw bytes of a file that is not text.
    Binary(Vec<u8>),
}

/// One page of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePage {
    /// What was read.
    pub content: Content,
    /// Offset the page actually starts at (moved past a BOM, or to a character start).
    pub offset: u64,
    /// Offset of the next page, or `None` when this page reaches the end of the file.
    pub next_offset: Option<u64>,
    /// Size of the whole file when it was opened.
    pub len: u64,
}

/// Reads one page of the file `path` below `root`.
///
/// The path must name a plain file; links, junctions, directories and devices are refused,
/// and the type is checked again on the open handle, not only on the path.
pub fn read(root: &Root, path: &RelPath, options: &ReadOptions) -> Result<FilePage, Error> {
    if path.is_root() {
        return Err(Error::NotAFile);
    }
    let pinned = pin(root, path)?;
    if !pinned.meta.is_file() {
        return Err(Error::NotAFile);
    }
    crate::path::between_steps();
    let mut file = open_plain(pinned)?;
    let len = file.metadata().map_err(|e| Error::io("read", e))?.len();
    if len > options.max_file_bytes {
        return Err(Error::TooLarge {
            len,
            max: options.max_file_bytes,
        });
    }
    let page_bytes = options.page_bytes.clamp(MIN_PAGE_BYTES, MAX_PAGE_BYTES);

    let head = read_at(&mut file, 0, SNIFF_BYTES)?;
    let Some(encoding) = sniff(&head) else {
        let offset = options.offset.min(len);
        let bytes = read_at(&mut file, offset, page_bytes)?;
        let end = offset + bytes.len() as u64;
        return Ok(FilePage {
            content: Content::Binary(bytes),
            offset,
            next_offset: (end < len).then_some(end),
            len,
        });
    };

    let start = options.offset.max(encoding.bom_len()).min(len);
    match encoding {
        Encoding::Utf8 { .. } => utf8_page(&mut file, encoding, start, page_bytes, len),
        Encoding::Utf16Le | Encoding::Utf16Be => {
            // Keep to whole code units.
            let start = start - (start - encoding.bom_len()) % 2;
            utf16_page(&mut file, encoding, start, page_bytes, len)
        }
    }
}

/// The file of a pinned path: its own handle, opened without following a link and checked
/// by [`pin`].
fn open_plain(pinned: Pinned) -> Result<File, Error> {
    if pinned.meta.file_type().is_symlink() || !pinned.meta.is_file() {
        return Err(Error::NotAFile);
    }
    let reparse = pinned.meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    let path = pinned.path.clone();
    if reparse {
        // A reparse point that is not a link, such as a cloud placeholder: open it the
        // normal way so the file system provides its content. The pinned handles stay
        // open meanwhile, so neither the file nor a folder above it can have been
        // replaced, and the new handle is the same file.
        let file = OpenOptions::new()
            .read(true)
            .open(&path)
            .map_err(|e| Error::io("open", e))?;
        let meta = file.metadata().map_err(|e| Error::io("open", e))?;
        drop(pinned);
        if !meta.is_file() {
            return Err(Error::NotAFile);
        }
        return Ok(file);
    }
    pinned.into_last().ok_or(Error::NotAFile)
}

fn read_at(file: &mut File, offset: u64, max: usize) -> Result<Vec<u8>, Error> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| Error::io("read", e))?;
    let mut buf = Vec::with_capacity(max);
    file.by_ref()
        .take(max as u64)
        .read_to_end(&mut buf)
        .map_err(|e| Error::io("read", e))?;
    Ok(buf)
}

/// The encoding of a file starting with `head`, or `None` for binary.
pub(crate) fn sniff(head: &[u8]) -> Option<Encoding> {
    if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Some(Encoding::Utf8 { bom: true });
    }
    if head.starts_with(&[0xFF, 0xFE]) {
        return Some(Encoding::Utf16Le);
    }
    if head.starts_with(&[0xFE, 0xFF]) {
        return Some(Encoding::Utf16Be);
    }
    if head.contains(&0) {
        return None;
    }
    match std::str::from_utf8(head) {
        Ok(_) => Some(Encoding::Utf8 { bom: false }),
        // Only a character cut by the end of the sniffed bytes.
        Err(e) if e.error_len().is_none() && head.len() == SNIFF_BYTES => {
            Some(Encoding::Utf8 { bom: false })
        }
        Err(_) => None,
    }
}

fn utf8_page(
    file: &mut File,
    encoding: Encoding,
    start: u64,
    page_bytes: usize,
    len: u64,
) -> Result<FilePage, Error> {
    let mut buf = read_at(file, start, page_bytes)?;
    // An offset inside a character moves forward to the next character start.
    let skip = buf
        .iter()
        .take(3)
        .take_while(|b| is_continuation(**b))
        .count();
    buf.drain(..skip);
    let start = start + skip as u64;
    let at_end = start + buf.len() as u64 >= len;
    if !at_end {
        let keep = complete_utf8_len(&buf);
        buf.truncate(keep);
    }
    let end = start + buf.len() as u64;
    let (text, lossy) = match String::from_utf8(buf) {
        Ok(text) => (text, false),
        Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), true),
    };
    Ok(FilePage {
        content: Content::Text {
            encoding,
            text,
            lossy,
        },
        offset: start,
        next_offset: (end < len).then_some(end),
        len,
    })
}

fn is_continuation(byte: u8) -> bool {
    byte & 0xC0 == 0x80
}

/// Length of `buf` without a character cut off at its end.
pub(crate) fn complete_utf8_len(buf: &[u8]) -> usize {
    let tail = buf.len().saturating_sub(4);
    for i in (tail..buf.len()).rev() {
        let Some(&byte) = buf.get(i) else { break };
        if is_continuation(byte) {
            continue;
        }
        let need = match byte {
            0x00..=0x7F => 1,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if i + need > buf.len() { i } else { buf.len() };
    }
    buf.len()
}

fn utf16_page(
    file: &mut File,
    encoding: Encoding,
    start: u64,
    page_bytes: usize,
    len: u64,
) -> Result<FilePage, Error> {
    let mut buf = read_at(file, start, page_bytes)?;
    let at_end = start + buf.len() as u64 >= len;
    let odd = buf.len() % 2 == 1;
    if odd && !at_end {
        buf.pop();
    }
    let (pairs, _) = buf.as_chunks::<2>();
    let units: Vec<u16> = pairs
        .iter()
        .map(|pair| match encoding {
            Encoding::Utf16Be => u16::from_be_bytes(*pair),
            _ => u16::from_le_bytes(*pair),
        })
        .collect();
    let mut units = units.as_slice();
    if !at_end && let Some((&last, rest)) = units.split_last() {
        // A high surrogate whose pair is on the next page waits for it.
        if (0xD800..=0xDBFF).contains(&last) {
            units = rest;
        }
    }
    let consumed = units.len() * 2;
    let mut lossy = odd && at_end;
    let text: String = char::decode_utf16(units.iter().copied())
        .map(|c| {
            c.unwrap_or_else(|_| {
                lossy = true;
                char::REPLACEMENT_CHARACTER
            })
        })
        .collect();
    let end = start + consumed as u64 + u64::from(odd && at_end);
    Ok(FilePage {
        content: Content::Text {
            encoding,
            text,
            lossy,
        },
        offset: start,
        next_offset: (end < len).then_some(end),
        len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_should_tell_text_from_binary() {
        assert_eq!(sniff(b"hello\n"), Some(Encoding::Utf8 { bom: false }));
        assert_eq!(sniff(b""), Some(Encoding::Utf8 { bom: false }));
        assert_eq!(
            sniff(&[0xEF, 0xBB, 0xBF, b'a']),
            Some(Encoding::Utf8 { bom: true })
        );
        assert_eq!(sniff(&[0xFF, 0xFE, b'a', 0]), Some(Encoding::Utf16Le));
        assert_eq!(sniff(&[0xFE, 0xFF, 0, b'a']), Some(Encoding::Utf16Be));
        assert_eq!(sniff(b"PK\x03\x04\x00\x00"), None);
        // Windows-1251 "привет": not UTF-8, so binary.
        assert_eq!(sniff(&[0xEF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]), None);
    }

    #[test]
    fn a_character_cut_at_the_sniff_edge_should_still_be_text() {
        let mut head = vec![b'a'; SNIFF_BYTES - 1];
        head.push(0xD0); // first byte of a two-byte letter
        assert_eq!(sniff(&head), Some(Encoding::Utf8 { bom: false }));
    }

    #[test]
    fn complete_utf8_len_should_drop_only_a_cut_character() {
        let text = "aж€😀".as_bytes();
        assert_eq!(complete_utf8_len(text), text.len());
        for cut in 1..text.len() {
            let keep = complete_utf8_len(&text[..cut]);
            assert!(std::str::from_utf8(&text[..keep]).is_ok(), "cut {cut}");
            assert!(cut - keep < 4);
        }
    }
}

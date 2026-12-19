//! Serialize all writes for one run. Registration normally queues one snapshot. If masks
//! arrive faster than disk I/O, apply the outstanding snapshot to the bounded history in
//! memory. Neither this callback nor the ring mutex waits for a disk operation.

use super::{LogStream, MAX_FILE_BYTES, remask_line};
use navak_redact::{KnownSecrets, Lang};
use std::io;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

mod owned;
#[cfg(windows)]
mod receipt;
#[cfg(windows)]
pub(crate) mod recovery;
use owned::OwnedFile;

struct State {
    history: History,
    pending: Option<(Arc<KnownSecrets>, Lang)>,
    requested: u64,
    attempted: u64,
    closing: bool,
    success: bool,
}

impl State {
    fn apply_pending(&mut self) {
        if let Some((known, lang)) = self.pending.take() {
            self.history.remask(&known, lang);
        }
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn queue_mask(&self, known: Arc<KnownSecrets>, lang: Lang) -> u64 {
        let mut state = self.lock();
        state.apply_pending();
        state.pending = Some((known, lang));
        state.requested += 1;
        self.changed.notify_all();
        state.requested
    }
    fn write_loop(&self, mut file: OwnedFile) {
        let mut written = 0;
        let mut retry = false;
        let mut delay = None::<Duration>;
        loop {
            let idle = |s: &mut State| s.attempted == s.requested && !s.closing;
            let mut state = match delay {
                Some(wait) => {
                    self.changed
                        .wait_timeout_while(self.lock(), wait, idle)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .changed
                    .wait_while(self.lock(), idle)
                    .unwrap_or_else(PoisonError::into_inner),
            };
            state.apply_pending();
            let revision = state.requested;
            let closing = state.closing;
            let replace = std::mem::take(&mut state.history.dirty) || retry;
            let end = state.history.len;
            let replace = replace || (cfg!(unix) && end != written);
            let start = if replace { 0 } else { written };
            let bytes = state.history.snapshot_from(start);
            drop(state);
            let result = if replace || bytes.len > 0 {
                file.publish(&bytes, (!replace).then_some(written))
            } else {
                Ok(())
            };
            drop(bytes);
            // Keep only the masked history after an error. A stopped server may never
            // append another line to trigger a retry when a reader releases the file.
            delay = match &result {
                Err(_) => Some(delay.map_or(Duration::from_millis(100), |d| {
                    (d * 2).min(Duration::from_secs(30))
                })),
                _ => None,
            };
            retry = result.is_err();
            if !retry {
                written = end;
            }
            {
                let mut state = self.lock();
                state.success = !retry;
                state.attempted = revision;
            }
            self.changed.notify_all();
            if closing {
                return;
            }
        }
    }
}

pub(super) struct DiskLog {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
}

/// A synchronous push can wait until its write was attempted after releasing the ring.
pub(super) struct WriteTicket(Arc<Shared>, u64);

impl WriteTicket {
    pub(super) fn wait(self) {
        drop(
            self.0
                .changed
                .wait_while(self.0.lock(), |s| s.attempted < self.1)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

impl DiskLog {
    pub(super) fn new(path: &Path, generation: &mut super::DiskGeneration) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                history: History::default(),
                pending: None,
                requested: 0,
                attempted: 0,
                closing: false,
                success: true,
            }),
            changed: Condvar::new(),
        });
        let writer = Arc::clone(&shared);
        // Reserve the writer before replacing the previous generation. Thread creation
        // can fail, in which case the last complete log must remain readable.
        let (send_file, receive_file) = std::sync::mpsc::sync_channel(0);
        let worker = thread::Builder::new()
            .name("preview-log".into())
            .spawn(move || {
                if let Ok(file) = receive_file.recv() {
                    writer.write_loop(file);
                }
            })?;
        let file = OwnedFile::new(path, generation)?;
        #[cfg(windows)]
        recovery::attach(
            file.directory_id,
            file.path().file_name().ok_or(io::ErrorKind::InvalidInput)?,
            &shared,
        );
        send_file
            .send(file)
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    pub(super) fn append(&self, stream: LogStream, text: &str, cut: bool) -> WriteTicket {
        let mut state = self.shared.lock();
        state.apply_pending();
        state.history.append(stream, text, cut);
        state.requested += 1;
        self.shared.changed.notify_all();
        WriteTicket(Arc::clone(&self.shared), state.requested)
    }

    pub(super) fn remask(&self, known: Arc<KnownSecrets>, lang: Lang) {
        self.shared.queue_mask(known, lang);
    }
}

impl Drop for DiskLog {
    fn drop(&mut self) {
        self.shared.lock().closing = true;
        self.shared.changed.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

// Offsets preserve original record boundaries even when the input contained a newline or
// ended with a literal cut marker. Each record costs four bytes, bounded by the file cap.
struct Record {
    len: u16,
    tag: u8,
    cut: bool,
}

// Keep record boundaries inside each block. A writer can hold an immutable snapshot
// while another thread appends or remasks without copying the whole project log.
const BLOCK_BYTES: usize = 8 * (super::MAX_LINE_BYTES + super::CUT_MARK.len() + "navak: \n".len());

#[derive(Default)]
struct Block {
    contents: Arc<String>,
    records: Vec<Record>,
}

#[derive(Default)]
struct History {
    blocks: Vec<Block>,
    len: usize,
    dirty: bool,
}

struct WriteBatch {
    #[cfg(windows)]
    records: Vec<u8>,
    parts: Vec<(Arc<String>, usize)>,
    len: usize,
}

impl WriteBatch {
    fn write_to(&self, writer: &mut impl io::Write) -> io::Result<()> {
        for (contents, offset) in &self.parts {
            writer.write_all(&contents.as_bytes()[*offset..])?;
        }
        Ok(())
    }
}

impl History {
    fn snapshot_from(&self, mut offset: usize) -> WriteBatch {
        debug_assert!(offset <= self.len);
        let len = self.len - offset;
        let mut parts = Vec::new();
        #[cfg(windows)]
        let mut records = Vec::new();
        for block in &self.blocks {
            if offset >= block.contents.len() {
                offset -= block.contents.len();
            } else {
                #[cfg(windows)]
                {
                    let mut end = 0;
                    for record in &block.records {
                        end += usize::from(record.len);
                        if end > offset {
                            records
                                .extend((record.len | (u16::from(record.cut) << 15)).to_le_bytes());
                        }
                    }
                }
                parts.push((Arc::clone(&block.contents), offset));
                offset = 0;
            }
        }
        WriteBatch {
            parts,
            len,
            #[cfg(windows)]
            records,
        }
    }

    fn append(&mut self, stream: LogStream, text: &str, cut: bool) {
        let tag = match stream {
            LogStream::Stdout => "out: ",
            LogStream::Stderr => "err: ",
            LogStream::Navak => "navak: ",
        };
        let len = tag.len() + text.len() + 1;
        if (self.len + len) as u64 > MAX_FILE_BYTES {
            return;
        }
        self.append_record(tag, text, cut);
    }

    fn append_record(&mut self, tag: &str, text: &str, cut: bool) {
        let len = tag.len() + text.len() + 1;
        if self
            .blocks
            .last()
            .is_none_or(|block| block.contents.len() + len > BLOCK_BYTES)
        {
            self.blocks.push(Block::default());
        }
        let last = self.blocks.len() - 1;
        let block = &mut self.blocks[last];
        let contents = Arc::make_mut(&mut block.contents);
        let required = contents.len() + len;
        if required > contents.capacity() {
            let capacity = (2 * contents.capacity()).clamp(required, BLOCK_BYTES);
            contents.reserve_exact(capacity - contents.len());
        }
        contents.push_str(tag);
        contents.push_str(text);
        contents.push('\n');
        block.records.push(Record {
            len: len as u16,
            tag: tag.len() as u8,
            cut,
        });
        self.len += len;
    }

    fn remask(&mut self, known: &KnownSecrets, lang: Lang) {
        let mut spare = MAX_FILE_BYTES as usize - self.len;
        let mut masked = String::new();
        let mut blocks = Vec::with_capacity(self.blocks.len());
        for mut block in std::mem::take(&mut self.blocks) {
            masked.clear();
            masked.reserve_exact(block.contents.len());
            let mut offset = 0;
            let mut changed = false;
            for record in &mut block.records {
                let end = offset + usize::from(record.len);
                let (tag, line) = block.contents[offset..end - 1].split_at(usize::from(record.tag));
                let mut text = line.to_owned();
                let marker = if record.cut { super::CUT_MARK.len() } else { 0 };
                let limit = (text.len() - marker + spare).min(super::MAX_LINE_BYTES);
                remask_line(&mut text, record.cut, known, lang, limit);
                let len = tag.len() + text.len() + 1;
                spare = spare + usize::from(record.len) - len;
                changed |= text != line;
                masked.push_str(tag);
                masked.push_str(&text);
                masked.push('\n');
                record.len = len as u16;
                offset = end;
            }
            if changed {
                self.dirty = true;
                self.len = self.len - block.contents.len() + masked.len();
                if masked.len() > BLOCK_BYTES {
                    // Growing labels may cross a block boundary. Keep complete records together.
                    let mut split = History::default();
                    let mut start = 0;
                    for record in block.records {
                        let end = start + usize::from(record.len);
                        let (tag, text) = masked[start..end - 1].split_at(usize::from(record.tag));
                        split.append_record(tag, text, record.cut);
                        start = end;
                    }
                    blocks.extend(split.blocks);
                    continue;
                }
                if let Some(previous) = Arc::get_mut(&mut block.contents) {
                    std::mem::swap(previous, &mut masked);
                } else {
                    block.contents = Arc::new(std::mem::take(&mut masked));
                }
            }
            blocks.push(block);
        }
        self.blocks = blocks;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logbuf::MAX_LINE_BYTES;

    #[test]
    fn writing_an_earlier_snapshot_preserves_its_bytes_across_append_and_remask() {
        let mut history = History::default();
        let line = format!("private-marker{}safe", " ".repeat(7900));
        for _ in 0..20 {
            history.append(LogStream::Stdout, &line, false);
        }
        assert!(history.blocks.len() > 1);
        let mut original = Vec::new();
        history.snapshot_from(0).write_to(&mut original).unwrap();
        let offset = BLOCK_BYTES + 7;
        let previous = history.snapshot_from(offset);
        history.append(LogStream::Navak, "next", false);
        history.remask(&KnownSecrets::from_values(["private-marker"]), Lang::En);
        let mut previous_bytes = Vec::new();
        previous.write_to(&mut previous_bytes).unwrap();
        assert_eq!(previous_bytes, original[offset..]);
        let mut latest = Vec::new();
        history.snapshot_from(0).write_to(&mut latest).unwrap();
        let text = String::from_utf8(latest).unwrap();
        assert!(!text.contains("private-marker"));
        assert!(text.ends_with("navak: next\n"));
        assert_eq!(text.matches("safe\n").count(), 20);
        assert!(
            history
                .blocks
                .iter()
                .all(|b| b.contents.len() <= BLOCK_BYTES)
        );
    }

    #[test]
    fn the_file_cap_includes_record_framing_and_mask_expansion() {
        let value = "maskme";
        let text = format!(
            "{value}{}safe",
            " ".repeat(MAX_LINE_BYTES - value.len() - 4)
        );
        let mut history = History::default();
        for _ in 0..(MAX_FILE_BYTES / MAX_LINE_BYTES as u64 + 1) {
            history.append(LogStream::Stderr, &text, false);
        }
        assert!(history.len as u64 <= MAX_FILE_BYTES);
        assert!(MAX_FILE_BYTES - (history.len as u64) < MAX_LINE_BYTES as u64 + 6);
        let records = history
            .blocks
            .iter()
            .map(|b| b.records.len())
            .sum::<usize>();
        history.remask(&KnownSecrets::from_values([value]), Lang::En);
        assert!(history.dirty);
        let mut bytes = Vec::new();
        history.snapshot_from(0).write_to(&mut bytes).unwrap();
        let contents = String::from_utf8(bytes).unwrap();
        assert!(!contents.contains(value));
        assert!(history.len as u64 <= MAX_FILE_BYTES);
        assert_eq!(
            history
                .blocks
                .iter()
                .flat_map(|b| &b.records)
                .map(|r| usize::from(r.len))
                .sum::<usize>(),
            history.len
        );
        assert_eq!(contents.matches("safe\n").count(), records);
        assert_eq!(
            history
                .blocks
                .iter()
                .map(|b| b.records.len())
                .sum::<usize>(),
            records
        );
    }
}

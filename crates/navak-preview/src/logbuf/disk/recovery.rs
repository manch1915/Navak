//! One background scan for the configured log directory per batch of registrations.
//! Only authenticated pairs can be edited. Active generations use their live writer.
use super::{
    Shared,
    owned::platform::{disk_path, freeze},
    receipt::{self, Receipt},
};
use crate::logbuf::PreviewMask;
use navak_files::Root;
use navak_redact::{KnownSecrets, Lang};
use navak_win::{file_rename::file_identity, file_transaction::Transaction};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, PoisonError, Weak},
    thread,
    time::Duration,
};

// Directory aliases refer to the same writer. The leaf retains its checked receipt spelling.
type Writers = HashMap<([u8; 24], OsString), Weak<Shared>>;
static ACTIVE: LazyLock<Mutex<Writers>> = LazyLock::new(Mutex::default);
pub(super) fn attach(directory_id: [u8; 24], leaf: &OsStr, writer: &Arc<Shared>) {
    let mut writers = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
    writers.retain(|_, w| w.strong_count() > 0);
    writers.insert((directory_id, leaf.to_owned()), Arc::downgrade(writer));
}

fn recover(dir: &Path, shared_snapshot: &Arc<KnownSecrets>, lang: Lang) -> io::Result<()> {
    let held = match Root::pin_local_dir(dir) {
        Ok(held) => held,
        Err(navak_files::Error::NotFound) => return Ok(()),
        Err(e) => return Err(io::Error::other(e)),
    };
    let frozen = freeze(&held)?;
    let dir_id = file_identity(&frozen)?;
    let root = disk_path(&held)?;
    let mut retry = None;
    let catalog = match Root::pin_local_dir(&root.join(receipt::CATALOG)) {
        Ok(held) => held,
        Err(navak_files::Error::NotFound) => return Ok(()),
        Err(e) => return Err(io::Error::other(e)),
    };
    let _catalog_guard = freeze(&catalog)?;
    for item in fs::read_dir(disk_path(&catalog)?)? {
        let item = item?;
        let name = item.file_name();
        let Some(leaf) = name.to_str().and_then(|s| s.strip_suffix(receipt::SUFFIX)) else {
            continue;
        };
        if navak_files::RelPath::root().join(leaf).is_err() {
            continue;
        }
        let path = root.join(leaf);
        // A local writer owns the complete history, including unpublished records.
        // Queue on it directly so the scanner never contends for its disk handles.
        let active = ACTIVE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(dir_id, OsString::from(leaf)))
            .and_then(Weak::upgrade);
        let result = if let Some(writer) = active {
            let revision = writer.queue_mask(shared_snapshot.clone(), lang);
            let state = writer
                .changed
                .wait_while(writer.lock(), |s| !s.closing && s.attempted < revision)
                .unwrap_or_else(PoisonError::into_inner);
            if state.closing || !state.success {
                Err(io::ErrorKind::WouldBlock.into())
            } else {
                Ok(())
            }
        } else {
            Transaction::run(|tx| {
                let mut index = tx.file(&item.path(), false)?;
                let mut file = tx.file(&path, false)?;
                let (receipt, mut history) = Receipt::verify(&mut index, dir_id, &mut file, &path)?;
                history.remask(shared_snapshot, lang);
                if history.dirty {
                    receipt.publish(&mut index, &mut file, &history.snapshot_from(0), None)?;
                }
                Ok(())
            })
        };
        if let Err(e) = result {
            match e.kind() {
                io::ErrorKind::InvalidData
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::NotFound => {}
                _ => retry = Some(e),
            }
        }
    }
    retry.map_or(Ok(()), Err)
}

#[derive(Default)]
struct Pending {
    snapshot: Option<Arc<KnownSecrets>>,
    running: bool,
}
struct Watch {
    dir: PathBuf,
    lang: Lang,
    pending: Mutex<Pending>,
}
impl Watch {
    fn queue(self: &Arc<Self>, known: Arc<KnownSecrets>) {
        let mut state = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        merge(&mut state.snapshot, known);
        if !state.running {
            let watcher = self.clone();
            state.running = thread::Builder::new()
                .name("preview-log-recovery".into())
                .spawn(move || watcher.run())
                .is_ok();
        }
    }
    fn run(self: &Arc<Self>) {
        let mut delay = Duration::from_millis(100);
        loop {
            let known = {
                let mut state = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(known) = state.snapshot.take() else {
                    state.running = false;
                    return;
                };
                known
            };
            if recover(&self.dir, &known, self.lang).is_err() {
                if Arc::strong_count(self) == 1 {
                    return;
                }
                let mut state = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
                merge(&mut state.snapshot, known);
                drop(state);
                thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_secs(30));
            } else {
                delay = Duration::from_millis(100)
            }
        }
    }
}
fn merge(slot: &mut Option<Arc<KnownSecrets>>, known: Arc<KnownSecrets>) {
    *slot = Some(match slot.take() {
        Some(previous) if !Arc::ptr_eq(&previous, &known) => {
            Arc::new(KnownSecrets::union([previous.as_ref(), known.as_ref()]))
        }
        _ => known,
    });
}
/// Remains registered for the mask owner's lifetime, including after the last sink.
pub(crate) fn watch(dir: &Path, mask: &dyn PreviewMask) {
    let Some(live) = mask.live_mask() else { return };
    let Ok(dir) = std::path::absolute(dir) else {
        return;
    };
    let key = format!("preview-log-v2:{dir:?}");
    let watch = Arc::new(Watch {
        dir,
        lang: live.get().lang(),
        pending: Mutex::default(),
    });
    live.known()
        .on_growth_once(key, move |known| watch.queue(known));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logbuf::{LogSink, LogStream};
    use navak_redact::{Redactor, Rules};

    #[test]
    fn recovery_uses_the_active_writer_for_another_spelling_of_its_directory() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("JournalRoot");
        let alias = home.path().join("journalroot");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&alias).unwrap();
        let directory_id = |p: &Path| Root::pin_local_dir(p).unwrap().identity().unwrap();
        let same = directory_id(&root) == directory_id(&alias);
        let name = "preview-record.log";
        let file = root.join(name);
        let mask = Redactor::new(Rules::builtin().unwrap(), KnownSecrets::default(), Lang::En);
        let writer = LogSink::new(Arc::new(mask), 8, 65536, Some(&file));
        let marker = "private-alias-fixture-value";
        writer.push(LogStream::Stdout, marker);
        assert!(fs::read_to_string(&file).unwrap().contains(marker));
        let known = Arc::new(KnownSecrets::from_values([marker]));
        recover(&alias, &known, Lang::En).unwrap();
        if !same {
            // A case-sensitive directory may contain both entries. Its neighbor cannot remask this file.
            assert!(fs::read_to_string(&file).unwrap().contains(marker));
            recover(&root, &known, Lang::En).unwrap();
        }
        assert!(!fs::read_to_string(&file).unwrap().contains(marker));
        writer.push(LogStream::Stdout, "after the mask");
        drop(writer);
        let contents = fs::read_to_string(file).unwrap();
        assert!(!contents.contains(marker));
        assert!(contents.ends_with("out: after the mask\n"));
    }
}

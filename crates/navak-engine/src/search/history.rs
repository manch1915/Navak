//! Durable replay restrictions. Only source identifiers (hashed) are recorded, never values.
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::local::{self, LocalRoot};
use navak_search::{SearchError, SearchIndex};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::os::windows::fs::MetadataExt as _;

pub(super) const RECOVERY: &str = "search cannot safely replay the old transcript prefix. Stop the engine to restore a verified masked index with its matching offsets and replay policy. To resume without a backup, stop the engine, put the single line start-after-current-history-v1 in index-remask.recover beside the index, then restart. This discards searchable history and indexes subsequent appends only; original transcripts are kept";
pub(super) const LIMITED: &str = "search covers subsequent complete records appended after each transcript was first observed in recovery mode. Pre-existing text and initial contents of newly discovered or replaced files are omitted. To restore full coverage, stop the engine and restore a verified masked index, its matching offsets and replay policy together";

const CONSENT: &str = "start-after-current-history-v1";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    future_only: bool,
    sessions: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    policy: T,
    checksum: [u8; 32],
}

impl Policy {
    fn protected(&self) -> bool {
        self.future_only || !self.sessions.is_empty()
    }
    fn checksum(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"skiff-search-replay-v1");
        hash.update([u8::from(self.future_only)]);
        for id in &self.sessions {
            hash.update(id.as_bytes());
            hash.update([0]);
        }
        hash.finalize().into()
    }
}

pub(super) struct History {
    path: PathBuf,
    consent: PathBuf,
    required: PathBuf,
    cached: Mutex<Option<Policy>>,
}

impl History {
    pub(super) fn new(data: &Path) -> Self {
        let result = Self {
            path: data.join("index-replay-policy-v1.json"),
            consent: data.join("index-remask.recover"),
            required: data.join("index-replay-policy.required"),
            cached: Mutex::new(None),
        };
        if let Ok(Some(saved)) = result.disk() {
            *result.lock() = Some(saved);
        }
        result
    }

    fn lock(&self) -> MutexGuard<'_, Option<Policy>> {
        self.cached.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn disk(&self) -> Result<Option<Policy>, SearchError> {
        let required = match local::read_file(&self.required, Some(32))? {
            Some(value) if value == b"skiff-search-replay-v1\n" => true,
            Some(_) => return Err(SearchError::MaskingIncomplete(RECOVERY)),
            None => false,
        };
        match local::read_file(&self.path, None)? {
            Some(bytes) => {
                let record: Envelope<Policy> = serde_json::from_slice(&bytes)
                    .map_err(|_| SearchError::MaskingIncomplete(RECOVERY))?;
                if record.checksum != record.policy.checksum()
                    || record.policy.protected() != required
                    || record.policy.sessions.iter().any(|id| {
                        id.len() != 64
                            || !id
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    })
                {
                    return Err(SearchError::MaskingIncomplete(RECOVERY));
                }
                Ok(Some(record.policy))
            }
            None if required => Err(SearchError::MaskingIncomplete(RECOVERY)),
            None => Ok(None),
        }
    }

    fn save(&self, policy: &Policy) -> Result<(), SearchError> {
        if policy.protected()
            && local::read_file(&self.required, Some(32))?.as_deref()
                != Some(b"skiff-search-replay-v1\n")
        {
            replace(&self.required, b"skiff-search-replay-v1\n")?;
        }
        let record = Envelope {
            policy,
            checksum: policy.checksum(),
        };
        replace(
            &self.path,
            &serde_json::to_vec(&record).map_err(io::Error::other)?,
        )?;
        Ok(())
    }

    pub(super) fn initialize(
        &self,
        index: &SearchIndex,
        offsets: &Path,
    ) -> Result<(), SearchError> {
        let mut cached = self.lock();
        if cached.is_none() {
            let policy = match self.disk()? {
                Some(p) => p,
                None => {
                    // Missing policy is normal for a new or legacy cache. Never bless
                    // an empty replacement index paired with old or unreadable offsets.
                    let commit = index.committed_opstamp()?;
                    let state = super::state::State::read(offsets)
                        .map_err(|_| SearchError::MaskingIncomplete(RECOVERY))?;
                    let previous = index.remask_receipt()?.map(|(_, before, _)| before);
                    let coherent = match state {
                        None => commit == 0,
                        Some(state) => state.opstamp == commit || Some(state.opstamp) == previous,
                    };
                    if !coherent {
                        return Err(SearchError::MaskingIncomplete(RECOVERY));
                    }
                    let mut p = Policy::default();
                    for id in index.previously_masked_sessions()? {
                        p.sessions.insert(key(&id));
                    }
                    self.save(&p)?;
                    p
                }
            };
            *cached = Some(policy);
        }
        Ok(())
    }

    /// Only a previously inventoried index with no protected sessions can be replaced
    /// automatically when its segments can no longer be read.
    pub(super) fn can_replace_unreadable(&self) -> Result<bool, SearchError> {
        Ok(self
            .disk()?
            .is_some_and(|p| !p.future_only && p.sessions.is_empty()))
    }

    pub(super) fn inventoried(&self) -> bool {
        self.lock().is_some()
    }

    pub(super) fn limited(&self) -> bool {
        self.lock().as_ref().is_some_and(|p| p.future_only)
    }

    pub(super) fn require_replayable(&self) -> Result<(), SearchError> {
        let cached = self.lock();
        match cached.as_ref() {
            Some(p) if !p.future_only && p.sessions.is_empty() => Ok(()),
            _ => Err(SearchError::MaskingIncomplete(RECOVERY)),
        }
    }

    pub(super) fn protected(&self, session: &str) -> Result<bool, SearchError> {
        let state = self.lock();
        let p = state
            .as_ref()
            .ok_or(SearchError::MaskingIncomplete(RECOVERY))?;
        Ok(!p.sessions.is_empty() && p.sessions.contains(&key(session)))
    }

    pub(super) fn future_only(&self) -> Result<bool, SearchError> {
        self.lock()
            .as_ref()
            .map(|p| p.future_only)
            .ok_or(SearchError::MaskingIncomplete(RECOVERY))
    }

    pub(super) fn protect(&self, session: &str) -> Result<(), SearchError> {
        let mut cached = self.lock();
        let p = cached
            .as_mut()
            .ok_or(SearchError::MaskingIncomplete(RECOVERY))?;
        if !p.future_only
            && p.sessions.insert(key(session))
            && let Err(error) = self.save(p)
        {
            *cached = None;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn recovery_permit(
        &self,
    ) -> Result<Option<navak_files::PinnedLocalFile>, SearchError> {
        let Some(mut permit) = local::open_file(&self.consent).map_err(|e| {
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput
            ) {
                SearchError::MaskingIncomplete(RECOVERY)
            } else {
                e.into()
            }
        })?
        else {
            return Ok(None);
        };
        let bytes = local::read_handle(&mut permit, Some(CONSENT.len() + 2))
            .map_err(|_| SearchError::MaskingIncomplete(RECOVERY))?;
        let line = bytes
            .strip_suffix(b"\r\n")
            .or_else(|| bytes.strip_suffix(b"\n"))
            .unwrap_or(&bytes);
        if line != CONSENT.as_bytes() {
            return Err(SearchError::MaskingIncomplete(RECOVERY));
        }
        Ok(Some(permit))
    }

    pub(super) fn recovery_requested(&self) -> Result<bool, SearchError> {
        Ok(self.recovery_permit()?.is_some())
    }

    pub(super) fn fence_all_sources(&self) -> Result<(), SearchError> {
        let mut cached = self.lock();
        let policy = Policy {
            future_only: true,
            sessions: BTreeSet::new(),
        };
        self.save(&policy)?;
        *cached = Some(policy);
        Ok(())
    }

    pub(super) fn finish_recovery(
        &self,
        permit: navak_files::PinnedLocalFile,
    ) -> Result<(), SearchError> {
        let parent = LocalRoot::open(
            self.consent
                .parent()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
        )?;
        let _frozen = parent.freeze()?;
        permit.check_plain().map_err(|_| SearchError::Foreign)?;
        drop(permit);
        fs::remove_file(parent.checked()?.join("index-remask.recover"))?;
        Ok(())
    }
}

/// A broken cache cannot answer Tantivy queries. Remove only known control files and
/// segment names registered by its managed directory. Never recursively delete a tree.
pub(super) fn discard_damaged_cache(root: &LocalRoot) -> Result<(), SearchError> {
    let _frozen = root.freeze()?;
    let files = damaged_files(root)?;
    remove_damaged_files(root, files)
}

/// Validate the persistent file list before handing it to the index writer and GC.
pub(super) fn registered_files(root: &LocalRoot) -> Result<BTreeSet<String>, SearchError> {
    let registry = root.checked()?.join(".managed.json");
    let managed: BTreeSet<String> = match local::read_file(&registry, None)? {
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| SearchError::Foreign)?,
        None => BTreeSet::new(),
    };
    if managed
        .iter()
        .any(|name| name != "meta.json" && !is_segment_name(name))
    {
        return Err(SearchError::Foreign);
    }
    Ok(managed)
}

fn damaged_files(root: &LocalRoot) -> Result<Vec<(String, PathBuf)>, SearchError> {
    let directory = root.checked()?;
    let managed = registered_files(root)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| SearchError::Foreign)?;
        let control = matches!(
            name.as_str(),
            "meta.json"
                | ".managed.json"
                | ".tantivy-meta.lock"
                | ".tantivy-writer.lock"
                | "skiff-search.version"
        );
        let meta = fs::symlink_metadata(entry.path())?;
        if !meta.is_file()
            || meta.file_attributes() & 0x400 != 0
            || !(control || managed.contains(&name) && is_segment_name(&name))
        {
            return Err(SearchError::Foreign);
        }
        files.push((name, entry.path()));
    }
    // On interruption leave the owners' registry and version recognizable until last.
    files.sort_by_key(|(name, _)| match name.as_str() {
        "skiff-search.version" => 2,
        ".managed.json" => 1,
        _ => 0,
    });
    root.checked()?;
    Ok(files)
}

fn remove_damaged_files(
    root: &LocalRoot,
    files: Vec<(String, PathBuf)>,
) -> Result<(), SearchError> {
    for (name, path) in files {
        root.checked()?;
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.file_attributes() & 0x400 != 0 {
            return Err(SearchError::Foreign);
        }
        if name == local::VERSION_FILE {
            local::overwrite_plain(&path, navak_search::version_marker().as_bytes())?;
        } else {
            fs::remove_file(path)?;
        }
    }
    root.checked()?;
    Ok(())
}

fn is_segment_name(name: &str) -> bool {
    let mut parts = name.split('.');
    let Some(id) = parts.next() else { return false };
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return false;
    }
    match (parts.next(), parts.next(), parts.next()) {
        (Some("store" | "idx" | "pos" | "term" | "fast" | "fieldnorm"), None, None)
        | (Some("store"), Some("temp"), None) => true,
        (Some(stamp), Some("del"), None) => {
            !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

fn key(session: &str) -> String {
    format!("{:x}", Sha256::digest(session.as_bytes()))
}

/// Publish complete data before a commit can refer to it.
pub(super) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing search data directory"))?;
    let held = LocalRoot::ensure(parent)?;
    let parent = held.checked()?;
    // The temporary guard is delete-on-close and cannot be renamed. Once it
    // exists, this pinned directory cannot be made into an empty junction, even
    // while MoveFileEx obtains the access it requires to publish the checkpoint.
    let frozen = held.freeze()?;
    let _anchor = tempfile::tempfile_in(parent)?;
    drop(frozen);
    let mut file = tempfile::Builder::new()
        .prefix(".search-checkpoint-")
        .make_in(parent, |name| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(name)
        })?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    // Close our writing handle before publishing. The generated name is private
    // to this transaction, and TempPath cleans up an unsuccessful publication.
    let temp = file.into_temp_path();
    #[cfg(windows)]
    {
        for attempt in 0.. {
            held.checked()?;
            match navak_win::file_rename::replace_write_through(&temp, path) {
                Ok(()) => break,
                Err(e) if attempt < 5 && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                    std::thread::sleep(std::time::Duration::from_millis(5 << attempt));
                }
                Err(e) => return Err(e),
            }
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(&temp, path)?;
        #[cfg(unix)]
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_consent_requires_one_bounded_plain_local_file() {
        let fixture = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let data = fixture.path().join("data");
        fs::create_dir(&data).unwrap();
        let history = History::new(&data);
        let marker = data.join("index-remask.recover");
        assert!(!history.recovery_requested().unwrap());
        fs::write(&marker, format!("{CONSENT}\r\n")).unwrap();
        let permit = history.recovery_permit().unwrap().unwrap();
        assert!(fs::rename(&marker, data.join("different")).is_err());
        drop(permit);
        let file = fs::OpenOptions::new().write(true).open(&marker).unwrap();
        file.set_len(1024 * 1024).unwrap();
        drop(file);
        assert!(history.recovery_requested().is_err());
        fs::write(&marker, format!("{CONSENT}\n\n")).unwrap();
        assert!(history.recovery_requested().is_err());
        fs::remove_file(&marker).unwrap();
        fs::write(outside.path().join("index-remask.recover"), CONSENT).unwrap();
        let link = fixture.path().join("linked-data");
        navak_win::junction::create(&link, outside.path()).unwrap();
        assert!(History::new(&link).recovery_requested().is_err());
        navak_win::junction::create(&marker, outside.path()).unwrap();
        assert!(history.recovery_requested().is_err());
        assert_eq!(
            fs::read_to_string(outside.path().join("index-remask.recover")).unwrap(),
            CONSENT
        );
    }

    #[test]
    fn cleanup_holds_the_original_directory_across_enumeration_and_final_unlink() {
        let fixture = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let directory = fixture.path().join("index");
        let moved = fixture.path().join("moved");
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("meta.json"), "owned fixture").unwrap();
        fs::write(
            directory.join(".managed.json"),
            b"[\"foreign-fixture.txt\"]",
        )
        .unwrap();
        let inventory_root = LocalRoot::open(&directory).unwrap();
        assert!(registered_files(&inventory_root).is_err());
        drop(inventory_root);
        let temporary = format!("{}.store.temp", "0".repeat(32));
        fs::write(directory.join(&temporary), "temporary segment fixture").unwrap();
        fs::write(
            directory.join(".managed.json"),
            serde_json::to_vec(std::slice::from_ref(&temporary)).unwrap(),
        )
        .unwrap();
        let sentinel = outside.path().join("meta.json");
        fs::write(&sentinel, "outside fixture").unwrap();
        let held = LocalRoot::open(&directory).unwrap();
        let frozen = held.freeze().unwrap();
        let entries = damaged_files(&held).unwrap();
        assert!(fs::rename(&directory, &moved).is_err());
        remove_damaged_files(&held, entries).unwrap();
        assert!(directory.is_dir());
        assert!(!directory.join(temporary).exists());
        assert!(navak_win::junction::mount_existing(&directory, outside.path()).is_err());
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "outside fixture");
        drop(frozen);
        drop(held);
        fs::rename(&directory, &moved).unwrap();
        navak_win::junction::create(&directory, outside.path()).unwrap();
        assert!(LocalRoot::ensure(&directory).is_err());
        assert_eq!(fs::read_to_string(sentinel).unwrap(), "outside fixture");
    }
}

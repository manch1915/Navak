//! Checked single-link NTFS files in one transaction under caller-pinned directories.
use std::os::windows::{
    ffi::OsStrExt,
    fs::MetadataExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::{
    fs::File,
    io,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CommitTransaction, CreateFileTransactedW, CreateTransaction, DELETE,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileDispositionInfo, OPEN_EXISTING, SetFileInformationByHandle,
};

/// A local transaction. Failure of any checked operation rolls the entire update back.
pub struct Transaction(OwnedHandle);

impl Transaction {
    /// Commit only after all edited handles have been closed.
    pub fn run<T>(work: impl FnOnce(&Self) -> io::Result<T>) -> io::Result<T> {
        // SAFETY: default attributes and no optional description.
        let raw = unsafe { CreateTransaction(null_mut(), null_mut(), 0, 0, 0, 0, null()) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful CreateTransaction transfers a CloseHandle-compatible handle.
        let tx = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
        let out = work(&tx)?;
        // SAFETY: the transaction remains live through the call.
        if unsafe { CommitTransaction(tx.0.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(out)
    }
    /// Create metadata or edit an existing regular file (never open a reparse target).
    pub fn file(&self, path: &Path, create_new: bool) -> io::Result<File> {
        self.open(
            path,
            if create_new {
                CREATE_NEW
            } else {
                OPEN_EXISTING
            },
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ,
        )
    }
    fn open(&self, path: &Path, mode: u32, access: u32, share: u32) -> io::Result<File> {
        let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
        if !path.is_absolute() || name.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        name.push(0);
        // SAFETY: name and transaction remain live through the call.
        let raw = unsafe {
            CreateFileTransactedW(
                name.as_ptr(),
                access,
                share,
                null(),
                mode,
                FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
                self.0.as_raw_handle(),
                null(),
                null(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful call transferred ownership.
        let file = unsafe { File::from_raw_handle(raw) };
        let m = file.metadata()?;
        if !m.is_file()
            || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || crate::file_links::link_count(&file).map_err(io::Error::other)? != 1
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(file)
    }
    /// Create a generation. Only an exact previously established ID permits replacement.
    pub fn generation(
        &self,
        path: &Path,
        previous: Option<[u8; 24]>,
    ) -> io::Result<(File, [u8; 24])> {
        if let Some(id) = previous {
            let old = self.open(path, OPEN_EXISTING, GENERIC_READ | DELETE, FILE_SHARE_READ)?;
            if crate::file_rename::file_identity(&old)? != id {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
            // SAFETY: the disposition targets the checked transaction-bound handle.
            if unsafe {
                SetFileInformationByHandle(
                    old.as_raw_handle(),
                    FileDispositionInfo,
                    (&raw const disposition).cast(),
                    size_of_val(&disposition) as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        let file = self.open(
            path,
            CREATE_NEW,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )?;
        let id = crate::file_rename::file_identity(&file)?;
        Ok((file, id))
    }
}
/// Start a fresh generation at a pinned name.
pub fn create(path: &Path, previous: Option<[u8; 24]>) -> io::Result<(File, [u8; 24])> {
    Transaction::run(|tx| tx.generation(path, previous))
}
/// Atomically edit a single-link regular file under pinned ancestors.
pub fn edit<T>(path: &Path, edit: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
    Transaction::run(|tx| edit(&mut tx.file(path, false)?))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn failed_new_generation_keeps_the_previous_object() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("synthetic.log");
        std::fs::write(&path, b"complete record\n")?;
        let original_id = crate::file_rename::file_identity(&File::open(&path)?)?;
        let error = Transaction::run(|tx| {
            let _new = tx.generation(&path, Some(original_id))?;
            Err::<(), _>(io::ErrorKind::Other.into())
        });
        assert_eq!(error.unwrap_err().kind(), io::ErrorKind::Other);
        assert_eq!(
            crate::file_rename::file_identity(&File::open(&path)?)?,
            original_id
        );
        assert_eq!(std::fs::read(&path)?, b"complete record\n");
        Ok(())
    }

    #[test]
    fn failed_edit_rolls_back_a_partial_write_and_truncation() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("synthetic.log");
        std::fs::write(&path, b"complete record\n")?;
        let failed: io::Result<()> = edit(&path, |file| {
            file.set_len(0)?;
            file.write_all(b"partial")?;
            Err(io::ErrorKind::WriteZero.into())
        });
        assert_eq!(
            failed.err().map(|e| e.kind()),
            Some(io::ErrorKind::WriteZero)
        );
        assert_eq!(std::fs::read(&path)?, b"complete record\n");
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
}

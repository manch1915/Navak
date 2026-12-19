//! The visible log and its record index commit together. The sealed receipt binds
//! both NTFS IDs, the directory ID and the exact leaf spelling to this account.
use super::{History, WriteBatch};
use navak_win::{file_proof, file_rename::file_identity};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
// Keep the authority apart from user-visible .log files. Moving an older public
// generation into place cannot bring its authority back with it.
pub(super) const CATALOG: &str = ".navak-preview-owners";
pub(super) const SUFFIX: &str = ".navak-owner";
const MAGIC: &[u8; 8] = b"SKPLOG02";
// Two running SHA-256 digests, magic, seal length, account-bound seal, then
// little-endian u16 records (length including framing, high bit = cut).
const INDEX_START: u64 = 64;
const MAX_SEAL: usize = 4096;
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
pub(super) fn name(catalog: &Path, path: &Path) -> io::Result<PathBuf> {
    let mut p = path.file_name().ok_or_else(invalid)?.to_owned();
    p.push(SUFFIX);
    Ok(catalog.join(p))
}
fn binding(dir: [u8; 24], index: &File, id: [u8; 24], path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = MAGIC.to_vec();
    bytes.extend(id);
    bytes.extend(dir);
    bytes.extend(file_identity(index)?);
    bytes.extend(path.file_name().ok_or_else(invalid)?.as_encoded_bytes());
    Ok(bytes)
}
#[derive(Clone, Default)]
pub(super) struct Revision {
    data: Sha256,
    index: Sha256,
}
impl Revision {
    fn stamp(&self) -> [u8; 64] {
        let mut bytes = [0; 64];
        bytes[..32].copy_from_slice(&self.data.clone().finalize());
        bytes[32..].copy_from_slice(&self.index.clone().finalize());
        bytes
    }
}
pub(super) struct Receipt {
    records: u64,
    rev: Revision,
}
impl Receipt {
    pub(super) fn create(
        f: &mut File,
        dir: [u8; 24],
        id: [u8; 24],
        path: &Path,
    ) -> io::Result<Self> {
        let seal = file_proof::seal(&binding(dir, f, id, path)?)?;
        if seal.len() > MAX_SEAL {
            return Err(invalid());
        }
        let rev = Revision::default();
        f.rewind()?;
        f.write_all(&rev.stamp())?;
        f.write_all(MAGIC)?;
        f.write_all(&(seal.len() as u32).to_le_bytes())?;
        f.write_all(&seal)?;
        let records = f.stream_position()?;
        f.set_len(records)?;
        Ok(Self { records, rev })
    }
    pub(super) fn identity(f: &mut File, dir: [u8; 24], path: &Path) -> io::Result<[u8; 24]> {
        f.seek(SeekFrom::Start(INDEX_START))?;
        let mut magic = [0; 8];
        f.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(invalid());
        }
        let mut length = [0; 4];
        f.read_exact(&mut length)?;
        let len = u32::from_le_bytes(length) as usize;
        if len > MAX_SEAL {
            return Err(invalid());
        }
        let mut seal = vec![0; len];
        f.read_exact(&mut seal)?;
        let signed = file_proof::unseal(&seal).map_err(|_| invalid())?;
        let id = signed
            .get(MAGIC.len()..MAGIC.len() + 24)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(invalid)?;
        if signed != binding(dir, f, id, path)? {
            return Err(invalid());
        }
        Ok(id)
    }
    pub(super) fn verify(
        f: &mut File,
        dir: [u8; 24],
        log: &mut File,
        path: &Path,
    ) -> io::Result<(Self, History)> {
        if Self::identity(f, dir, path)? != file_identity(log)? {
            return Err(invalid());
        }
        let records = f.stream_position()?;
        let count = f
            .metadata()?
            .len()
            .checked_sub(records)
            .ok_or_else(invalid)?;
        let byte_count = log.metadata()?.len();
        if byte_count > super::MAX_FILE_BYTES || count % 2 != 0 || count / 2 > byte_count / 6 {
            return Err(invalid());
        }
        let mut rev = Revision::default();
        let mut history = History::default();
        let mut index = std::io::BufReader::new(&mut *f);
        let mut data = std::io::BufReader::new(log);
        let mut line = Vec::new();
        for _ in 0..count / 2 {
            let mut entry = [0; 2];
            index.read_exact(&mut entry)?;
            rev.index.update(entry);
            let entry = u16::from_le_bytes(entry);
            let len = usize::from(entry & 0x7fff);
            let cut = entry & 0x8000 != 0;
            if !(6..=super::super::MAX_LINE_BYTES + super::super::CUT_MARK.len() + 8).contains(&len)
            {
                return Err(invalid());
            }
            line.resize(len, 0);
            data.read_exact(&mut line)?;
            rev.data.update(&line);
            let framed = std::str::from_utf8(&line)
                .map_err(|_| invalid())?
                .strip_suffix('\n')
                .ok_or_else(invalid)?;
            let (tag, text) = ["out: ", "err: ", "navak: "]
                .into_iter()
                .find_map(|tag| framed.strip_prefix(tag).map(|body| (tag, body)))
                .ok_or_else(invalid)?;
            let body = if cut {
                text.strip_suffix(super::super::CUT_MARK)
                    .ok_or_else(invalid)?
            } else {
                text
            };
            if body.len() > super::super::MAX_LINE_BYTES {
                return Err(invalid());
            }
            history.append_record(tag, text, cut);
        }
        if history.len as u64 != byte_count {
            return Err(invalid());
        }
        let receipt = Self { records, rev };
        receipt.check_revision(f)?;
        Ok((receipt, history))
    }
    fn check_revision(&self, index: &mut File) -> io::Result<()> {
        index.rewind()?;
        let mut current = [0; 64];
        index.read_exact(&mut current)?;
        if current != self.rev.stamp() {
            return Err(invalid());
        }
        Ok(())
    }
    pub(super) fn publish(
        &self,
        index: &mut File,
        data: &mut File,
        bytes: &WriteBatch,
        offset: Option<usize>,
    ) -> io::Result<Revision> {
        self.check_revision(index)?;
        let mut rev = if offset.is_some() {
            self.rev.clone()
        } else {
            Revision::default()
        };
        if let Some(offset) = offset {
            if data.seek(SeekFrom::End(0))? != offset as u64 {
                return Err(invalid());
            }
            index.seek(SeekFrom::End(0))?;
        } else {
            data.rewind()?;
            index.seek(SeekFrom::Start(self.records))?;
        }
        for (text, skip) in &bytes.parts {
            rev.data.update(&text.as_bytes()[*skip..]);
        }
        bytes.write_to(data)?;
        rev.index.update(&bytes.records);
        index.write_all(&bytes.records)?;
        if offset.is_none() {
            let end = index.stream_position()?;
            index.set_len(end)?;
            data.set_len(bytes.len as u64)?;
        }
        index.rewind()?;
        index.write_all(&rev.stamp())?;
        Ok(rev)
    }
    pub(super) fn committed(&mut self, revision: Revision) {
        self.rev = revision
    }
}

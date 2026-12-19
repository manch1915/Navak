//! One authenticated snapshot. A writer holds the lock across read, edit and rename.
use crate::{Error, MAX_SECRET_LEN, Result, directory};
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::{aead, hkdf};
use rustix::fs::{self, AtFlags, OFlags};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use zeroize::Zeroizing;

pub(super) const MAX_ITEMS: usize = 4_096;
const MAX_PAYLOAD: usize = 4 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"SKVAULT1";
const SALT_SIZE: usize = 32;
const TAG_SIZE: usize = 16;
pub(super) const FILE: &str = "vault.bin";
type Records = BTreeMap<String, Zeroizing<Vec<u8>>>;

pub(super) struct Vault {
    profile: crate::profile::Profile,
    key: Zeroizing<[u8; 32]>,
}
impl Vault {
    pub(super) fn new(path: &Path, mut input: impl Read) -> Result<Self> {
        let mut key = Zeroizing::new([0; 32]);
        input.read_exact(key.as_mut()).map_err(|_| Error::Invalid)?;
        let mut extra = Zeroizing::new([0; 1]);
        if input.read(extra.as_mut()).map_err(|_| Error::Invalid)? != 0 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            profile: crate::profile::Profile::open(path)?,
            key,
        })
    }

    fn cipher(&self, salt: &[u8]) -> Result<aead::LessSafeKey> {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&self.key[..]);
        let purpose = [
            // The v1 vault format fixes this derivation context for existing encrypted profiles.
            b"skiff/credentials/v1/AES-256-GCM".as_slice(),
            self.profile.id.as_slice(),
        ];
        let okm = prk
            .expand(&purpose, &aead::AES_256_GCM)
            .map_err(|_| Error::Unavailable)?;
        Ok(aead::LessSafeKey::new(aead::UnboundKey::from(okm)))
    }

    fn load(&self, guard: &File, published: bool) -> Result<Records> {
        let Some(file) = directory::open_private(&self.profile.dir, FILE, OFlags::RDONLY)? else {
            return if published {
                Err(Error::Damaged)
            } else {
                Ok(Records::new())
            };
        };
        const LIMIT: usize = MAGIC.len() + SALT_SIZE + MAX_PAYLOAD + TAG_SIZE;
        let size = file.metadata().map_err(|_| Error::Unavailable)?.len();
        if size > LIMIT as u64 {
            return Err(Error::Limit);
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(size as usize));
        file.take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Unavailable)?;
        if bytes.len() > LIMIT {
            return Err(Error::Limit);
        }
        let (header, body) = bytes
            .split_at_mut_checked(MAGIC.len() + SALT_SIZE)
            .ok_or(Error::Damaged)?;
        let salt = header.strip_prefix(MAGIC).ok_or(Error::Damaged)?;
        // Each random salt produces an independent one-message AEAD key.
        let plain = self
            .cipher(salt)?
            .open_in_place(
                aead::Nonce::assume_unique_for_key([0; 12]),
                aead::Aad::from(&header[..]),
                body,
            )
            .map_err(|_| Error::Damaged)?;
        let records = decode(plain)?;
        self.profile.validate(guard)?;
        if !published {
            // Recover an interrupted first publication only after authenticating
            // the whole snapshot under this profile's id and externally supplied key.
            self.profile.mark(guard)?;
        }
        Ok(records)
    }

    fn save(&self, guard: &File, published: bool, records: &Records) -> Result<()> {
        let mut body = encode(records)?;
        let mut header = [0; MAGIC.len() + SALT_SIZE];
        header[..MAGIC.len()].copy_from_slice(MAGIC);
        let salt = &mut header[MAGIC.len()..];
        SystemRandom::new()
            .fill(salt)
            .map_err(|_| Error::Unavailable)?;
        let key = self.cipher(salt)?;
        let suffix: String = salt[..16].iter().map(|b| format!("{b:02x}")).collect();
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key([0; 12]),
            aead::Aad::from(&header),
            &mut *body,
        )
        .map_err(|_| Error::Unavailable)?;
        let name = format!(".vault-{suffix}.tmp");
        let mut temp = directory::open_private(
            &self.profile.dir,
            &name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
        )?
        .ok_or(Error::Unavailable)?;
        let result = (|| {
            temp.write_all(&header)
                .and_then(|()| temp.write_all(&body))
                .and_then(|()| temp.sync_all())
                .map_err(|_| Error::Unavailable)?;
            self.profile.validate(guard)?;
            fs::renameat(&self.profile.dir, name.as_str(), &self.profile.dir, FILE)
                .map_err(|_| Error::Unavailable)?;
            fs::fsync(&self.profile.dir).map_err(|_| Error::Unavailable)?;
            if !published {
                self.profile.mark(guard)?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::unlinkat(&self.profile.dir, name.as_str(), AtFlags::empty());
        }
        result
    }

    pub(super) fn read(&self, target: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let (guard, published) = self.profile.lock()?;
        Ok(self.load(&guard, published)?.remove(target))
    }
    pub(super) fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let (guard, published) = self.profile.lock()?;
        Ok(self
            .load(&guard, published)?
            .into_keys()
            .filter(|name| name.starts_with(prefix))
            .collect())
    }
    pub(super) fn records(&self, prefix: &str) -> Result<Records> {
        let (guard, published) = self.profile.lock()?;
        let mut records = self.load(&guard, published)?;
        records.retain(|target, _| target.starts_with(prefix));
        Ok(records)
    }
    pub(super) fn write(&self, target: &str, record: &[u8]) -> Result<()> {
        let (guard, published) = self.profile.lock()?;
        let mut entries = self.load(&guard, published)?;
        entries.insert(target.to_owned(), Zeroizing::new(record.to_vec()));
        self.save(&guard, published, &entries)
    }
    pub(super) fn delete(&self, target: &str) -> Result<bool> {
        let (guard, published) = self.profile.lock()?;
        let mut entries = self.load(&guard, published)?;
        if entries.remove(target).is_none() {
            return Ok(false);
        }
        self.save(&guard, published, &entries)?;
        Ok(true)
    }
}

fn encode(records: &Records) -> Result<Zeroizing<Vec<u8>>> {
    if records.len() > MAX_ITEMS {
        return Err(Error::Limit);
    }
    let size = 4 + records
        .iter()
        .map(|(name, value)| 4 + name.len() + value.len())
        .sum::<usize>();
    if size > MAX_PAYLOAD {
        return Err(Error::Limit);
    }
    let mut out = Zeroizing::new(Vec::with_capacity(size + TAG_SIZE));
    out.extend_from_slice(&(records.len() as u32).to_le_bytes());
    for (name, value) in records {
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(value.len() as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(value);
    }
    Ok(out)
}
fn take<'a>(bytes: &mut &'a [u8], count: usize) -> Result<&'a [u8]> {
    let (value, rest) = bytes.split_at_checked(count).ok_or(Error::Damaged)?;
    *bytes = rest;
    Ok(value)
}
fn decode(mut bytes: &[u8]) -> Result<Records> {
    let count = u32::from_le_bytes(
        take(&mut bytes, 4)?
            .try_into()
            .map_err(|_| Error::Damaged)?,
    ) as usize;
    if count > MAX_ITEMS {
        return Err(Error::Limit);
    }
    let mut map = Records::new();
    for _ in 0..count {
        let lengths = take(&mut bytes, 4)?;
        let key_len = u16::from_le_bytes([lengths[0], lengths[1]]) as usize;
        let value_len = u16::from_le_bytes([lengths[2], lengths[3]]) as usize;
        let name = std::str::from_utf8(take(&mut bytes, key_len)?).map_err(|_| Error::Damaged)?;
        crate::validate(name).map_err(|_| Error::Damaged)?;
        if !(12..=MAX_SECRET_LEN + 12).contains(&value_len) {
            return Err(Error::Damaged);
        }
        let record = take(&mut bytes, value_len)?;
        if !record.starts_with(crate::RECORD)
            || map
                .insert(name.to_owned(), Zeroizing::new(record.to_vec()))
                .is_some()
        {
            return Err(Error::Damaged);
        }
    }
    if !bytes.is_empty() {
        return Err(Error::Damaged);
    }
    Ok(map)
}

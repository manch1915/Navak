//! Paired devices in the engine database. Pairing, activity and revocation use
//! separate writes so an old authentication snapshot cannot restore trust.

use navak_core::devices::{DevicePage, TrustedDevice};
use navak_remote::{
    Device, DeviceId, DeviceKey, DeviceStore, Millis, Scope, Scopes, StoreError, TokenHash,
};
use rusqlite::types::Type;
use rusqlite::{OptionalExtension, Row, params};

use crate::{Db, Error, Result, Store};

const PAGE_SIZE: usize = 200;
const DEVICE_FIELDS: &str =
    "id,name,scopes,created_at,last_seen_at,revoked_at,public_key,token_sha256";

fn scope_bit(scope: Scope) -> u8 {
    match scope {
        Scope::Read => 1,
        Scope::Send => 2,
        Scope::Approve => 4,
    }
}

fn scopes(row: &Row<'_>) -> rusqlite::Result<Scopes> {
    let mask: u8 = row.get(2)?;
    if mask > 7 {
        return Err(invalid(2, Type::Integer));
    }
    Ok(Scope::ALL
        .into_iter()
        .filter(|s| mask & scope_bit(*s) != 0)
        .collect())
}

fn invalid(column: usize, kind: Type) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, kind, "invalid stored device".into())
}

fn read_id(row: &Row<'_>) -> rusqlite::Result<DeviceId> {
    DeviceId::parse(&row.get::<_, String>(0)?).ok_or_else(|| invalid(0, Type::Text))
}

fn read_device(row: &Row<'_>) -> rusqlite::Result<Device> {
    let key =
        DeviceKey::from_bytes(&row.get::<_, Vec<u8>>(6)?).ok_or_else(|| invalid(6, Type::Blob))?;
    let hash: [u8; 32] = row
        .get::<_, Vec<u8>>(7)?
        .try_into()
        .map_err(|_| invalid(7, Type::Blob))?;
    Ok(Device {
        id: read_id(row)?,
        name: row.get(1)?,
        scopes: scopes(row)?,
        created_at: row.get(3)?,
        last_seen_at: row.get(4)?,
        revoked_at: row.get(5)?,
        key,
        token_hash: TokenHash::from_bytes(hash),
    })
}

fn backend(_: Error) -> StoreError {
    StoreError::Backend("paired-device database operation failed".into())
}

pub(crate) fn current_device(conn: &rusqlite::Connection, id: &DeviceId) -> Result<Option<Device>> {
    let sql = format!("SELECT {DEVICE_FIELDS} FROM remote_devices WHERE id=?1");
    Ok(conn
        .prepare_cached(&sql)?
        .query_row([id.as_str()], read_device)
        .optional()?)
}

impl Db {
    /// A bounded, stable page of owner-visible metadata. Selects no credential material.
    pub fn device_page(&self, after: Option<&DeviceId>) -> Result<DevicePage> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id,name,scopes,created_at,last_seen_at,revoked_at FROM remote_devices
             WHERE id > ?1 ORDER BY id LIMIT ?2",
        )?;
        let mut devices = stmt
            .query_map(
                params![after.map_or("", DeviceId::as_str), PAGE_SIZE + 1],
                |r| {
                    Ok(TrustedDevice {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        scopes: scopes(r)?.iter().map(|s| s.as_str().to_owned()).collect(),
                        created_at: r.get(3)?,
                        last_seen_at: r.get(4)?,
                        revoked_at: r.get(5)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_cursor = if devices.len() > PAGE_SIZE {
            devices.truncate(PAGE_SIZE);
            devices.last().map(|d| d.id.clone())
        } else {
            None
        };
        Ok(DevicePage {
            devices,
            next_cursor,
        })
    }
}

impl DeviceStore for Store {
    fn list(&self) -> std::result::Result<Vec<Device>, StoreError> {
        self.call_blocking(|db| {
            let sql = format!("SELECT {DEVICE_FIELDS} FROM remote_devices ORDER BY id");
            let mut stmt = db.conn.prepare_cached(&sql)?;
            Ok(stmt
                .query_map([], read_device)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .map_err(backend)
    }

    fn by_token_hash(&self, hash: TokenHash) -> std::result::Result<Option<Device>, StoreError> {
        self.call_blocking(move |db| {
            let sql = format!("SELECT {DEVICE_FIELDS} FROM remote_devices WHERE token_sha256=?1");
            Ok(db
                .conn
                .prepare_cached(&sql)?
                .query_row([hash.as_bytes().as_slice()], read_device)
                .optional()?)
        })
        .map_err(backend)
    }

    fn get(&self, id: &DeviceId) -> std::result::Result<Option<Device>, StoreError> {
        let id = id.clone();
        self.call_blocking(move |db| current_device(&db.conn, &id))
            .map_err(backend)
    }

    fn insert(&self, device: Device) -> std::result::Result<(), StoreError> {
        if navak_remote::device::clean_name(&device.name).as_ref() != Some(&device.name) {
            return Err(StoreError::Backend("invalid paired-device name".into()));
        }
        self.call_blocking(move |db| {
            let mask = device.scopes.iter().fold(0, |bits, scope| bits | scope_bit(scope));
            db.conn.execute(
                "INSERT INTO remote_devices(id,name,public_key,token_sha256,scopes,created_at,last_seen_at,revoked_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![device.id.as_str(), device.name, device.key.as_bytes(), device.token_hash.as_bytes().as_slice(),
                        mask, device.created_at, device.last_seen_at, device.revoked_at],
            )?;
            Ok(())
        }).map_err(backend)
    }

    fn touch(
        &self,
        id: &DeviceId,
        hash: TokenHash,
        now: Millis,
    ) -> std::result::Result<bool, StoreError> {
        let id = id.clone();
        self.call_blocking(move |db| {
            Ok(db.conn.execute(
                "UPDATE remote_devices SET last_seen_at=max(last_seen_at,?1)
             WHERE id=?2 AND token_sha256=?3 AND revoked_at IS NULL",
                params![now, id.as_str(), hash.as_bytes().as_slice()],
            )? == 1)
        })
        .map_err(backend)
    }

    fn revoke(&self, id: &DeviceId, now: Millis) -> std::result::Result<bool, StoreError> {
        let id = id.clone();
        self.call_blocking(move |db| {
            Ok(db.conn.execute(
                "UPDATE remote_devices SET revoked_at=?1 WHERE id=?2 AND revoked_at IS NULL",
                params![now, id.as_str()],
            )? == 1)
        })
        .map_err(backend)
    }

    fn revoke_all(&self, now: Millis) -> std::result::Result<Vec<DeviceId>, StoreError> {
        self.call_blocking(move |db| {
            let tx = db.conn.transaction()?;
            let ids = tx
                .prepare(
                    "UPDATE remote_devices SET revoked_at=?1 WHERE revoked_at IS NULL RETURNING id",
                )?
                .query_map([now], read_id)?
                .collect::<rusqlite::Result<_>>()?;
            tx.commit()?;
            Ok(ids)
        })
        .map_err(backend)
    }

    fn delete(&self, id: &DeviceId) -> std::result::Result<bool, StoreError> {
        let id = id.clone();
        self.call_blocking(move |db| {
            Ok(db
                .conn
                .execute("DELETE FROM remote_devices WHERE id=?1", [id.as_str()])?
                == 1)
        })
        .map_err(backend)
    }
}

#[cfg(test)]
mod tests;

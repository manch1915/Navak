//! Settings sync between two paired engines: last writer wins, per key.
//!
//! Settings are a flat set of keys edited by one person, so a conflict means the same key
//! changed on both machines between exchanges; the later change wins. "Later" is decided
//! by hybrid logical clocks (wall time, a counter, then the machine id), so it does not
//! depend on the two wall clocks agreeing and ties break the same way on both sides.
//!
//! Secrets never sync: keys that look like secrets (and machine-local keys such as paths
//! and the remote access settings themselves) are refused on write, left out of exports and
//! dropped from imports. A schedule has an owner machine (a synced key of its own): every
//! machine sees the schedule, only the owner runs it.
//!
//! This module defines the merge rules. The typed local theme exchange and schedule
//! ownership are described in `WIRING.md`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::clock::{DAY, Millis};

/// A machine's id in sync (stable per installation).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MachineId(pub String);

/// A hybrid logical clock reading. Ordered by wall time, then counter, then machine.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Stamp {
    /// Wall-clock milliseconds (never behind any stamp this machine has seen).
    pub wall: Millis,
    /// Orders events within the same millisecond.
    pub counter: u32,
    /// Breaks the last ties.
    pub machine: MachineId,
}

/// One key's value as synced; `None` is a deletion (kept so the deletion wins over an
/// older value on the other side).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncEntry {
    /// The setting key, e.g. `ui.theme` or `schedule.nightly.owner`.
    pub key: String,
    /// The value, or `None` for deleted.
    pub value: Option<Value>,
    /// When and where it was written.
    pub stamp: Stamp,
}

/// Why a write was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SyncError {
    /// The key holds a secret or a machine-local setting.
    #[error("`{0}` does not sync")]
    NotSyncable(String),
    /// No later logical time can be represented.
    #[error("the settings clock is exhausted")]
    ClockExhausted,
}

/// What a merge did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// Keys whose value changed here.
    pub applied: Vec<String>,
    /// Entries dropped because the key does not sync (a secret or a local key).
    pub refused: usize,
    /// Entries dropped because their stamp is too far ahead of this machine's clock.
    pub from_the_future: usize,
}

/// How far ahead of the local clock an incoming stamp may be. A machine whose clock is
/// set years ahead would otherwise win every conflict forever.
pub const MAX_DRIFT: Millis = DAY;

/// Whether `key` may sync. Refused: anything that names a secret, token, password,
/// credential or key in any segment; machine-local groups (`paths`, `machine`, `remote`,
/// `autostart`, `devices`); MCP secrets.
pub fn is_syncable(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 256 {
        return false;
    }
    const LOCAL_GROUPS: [&str; 6] = ["paths", "machine", "remote", "autostart", "devices", "sync"];
    let first = lower.split('.').next().unwrap_or_default();
    if LOCAL_GROUPS.contains(&first) {
        return false;
    }
    const SECRET_WORDS: [&str; 6] = [
        "secret",
        "token",
        "password",
        "passwd",
        "credential",
        "vapid",
    ];
    lower.split('.').all(|segment| {
        let words: Vec<&str> = segment.split(['_', '-']).collect();
        !SECRET_WORDS.iter().any(|w| segment.contains(w))
            && !words
                .iter()
                .any(|w| *w == "key" || *w == "apikey" || *w == "keys")
    })
}

/// One machine's synced settings.
#[derive(Debug, Clone)]
pub struct Replica {
    machine: MachineId,
    last: (Millis, u32),
    entries: BTreeMap<String, SyncEntry>,
}

impl Replica {
    /// An empty replica on `machine`.
    pub fn new(machine: MachineId) -> Self {
        Self {
            machine,
            last: (0, 0),
            entries: BTreeMap::new(),
        }
    }

    /// A replica restored from `entries` (what [`Self::export`] gave before a restart).
    pub fn restore(machine: MachineId, entries: Vec<SyncEntry>) -> Self {
        let mut replica = Self::new(machine);
        for entry in entries {
            if is_syncable(&entry.key) {
                replica.last = replica.last.max((entry.stamp.wall, entry.stamp.counter));
                replica.entries.insert(entry.key.clone(), entry);
            }
        }
        replica
    }

    /// This machine.
    pub fn machine(&self) -> &MachineId {
        &self.machine
    }

    /// A value, unless missing or deleted.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.get(key)?.value.as_ref()
    }

    /// Write a value here at `now`.
    pub fn set(&mut self, key: &str, value: Value, now: Millis) -> Result<(), SyncError> {
        self.write(key, Some(value), now)
    }

    /// Delete a value here at `now`.
    pub fn delete(&mut self, key: &str, now: Millis) -> Result<(), SyncError> {
        self.write(key, None, now)
    }

    /// Everything to send to the other machine. Secret and local keys are filtered again
    /// here, whatever got into the map.
    pub fn export(&self) -> Vec<SyncEntry> {
        self.entries
            .values()
            .filter(|e| is_syncable(&e.key))
            .cloned()
            .collect()
    }

    /// Take the other machine's entries: for each key the entry with the later stamp wins.
    pub fn merge(&mut self, incoming: Vec<SyncEntry>, now: Millis) -> MergeReport {
        let mut report = MergeReport::default();
        for entry in incoming {
            if !is_syncable(&entry.key) {
                report.refused += 1;
                continue;
            }
            if entry.stamp.wall > now.saturating_add(MAX_DRIFT) {
                report.from_the_future += 1;
                continue;
            }
            self.observe(&entry.stamp, now);
            let newer = self
                .entries
                .get(&entry.key)
                .is_none_or(|local| entry.stamp > local.stamp);
            if newer {
                report.applied.push(entry.key.clone());
                self.entries.insert(entry.key.clone(), entry);
            }
        }
        report
    }

    /// The machine that runs schedule `id`.
    pub fn schedule_owner(&self, id: &str) -> Option<MachineId> {
        self.get(&schedule_owner_key(id))
            .and_then(Value::as_str)
            .map(|s| MachineId(s.to_owned()))
    }

    /// Make this machine the owner of schedule `id` (on creation, or when the owner moves
    /// it here).
    pub fn own_schedule(&mut self, id: &str, now: Millis) -> Result<(), SyncError> {
        let me = Value::String(self.machine.0.clone());
        self.set(&schedule_owner_key(id), me, now)
    }

    /// Whether this machine runs schedule `id`. A schedule without an owner runs nowhere,
    /// so that two machines never both run it; the engine sets the owner on creation.
    pub fn runs_schedule_here(&self, id: &str) -> bool {
        self.schedule_owner(id).as_ref() == Some(&self.machine)
    }

    fn write(&mut self, key: &str, value: Option<Value>, now: Millis) -> Result<(), SyncError> {
        if !is_syncable(key) {
            return Err(SyncError::NotSyncable(key.to_owned()));
        }
        let stamp = self.tick(now)?;
        self.entries.insert(
            key.to_owned(),
            SyncEntry {
                key: key.to_owned(),
                value,
                stamp,
            },
        );
        Ok(())
    }

    /// Each local write must sort strictly after the last observed clock.
    fn tick(&mut self, now: Millis) -> Result<Stamp, SyncError> {
        self.last = next_local_time(self.last, now)?;
        Ok(Stamp {
            wall: self.last.0,
            counter: self.last.1,
            machine: self.machine.clone(),
        })
    }

    /// Move the clock past a stamp received from the other machine.
    fn observe(&mut self, remote: &Stamp, now: Millis) {
        let latest = self.last.max((remote.wall, remote.counter));
        self.last = if now > latest.0 {
            (now, 0)
        } else {
            // At the last representable time we can still merge existing entries.
            // A new local write must then return ClockExhausted.
            successor(latest).unwrap_or(latest)
        };
    }
}

/// Advance beyond every local or received event, even if physical time moves backwards.
pub(crate) fn next_local_time(
    last: (Millis, u32),
    now: Millis,
) -> Result<(Millis, u32), SyncError> {
    if now > last.0 {
        Ok((now, 0))
    } else {
        successor(last).ok_or(SyncError::ClockExhausted)
    }
}

/// Carry a full counter into the next millisecond.
fn successor((wall, counter): (Millis, u32)) -> Option<(Millis, u32)> {
    match counter.checked_add(1) {
        Some(next) => Some((wall, next)),
        None => wall.checked_add(1).map(|next| (next, 0)),
    }
}

/// The key that holds the owner machine of schedule `id`.
pub fn schedule_owner_key(id: &str) -> String {
    format!("schedule.{id}.owner")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_and_local_keys_should_not_sync() {
        for key in [
            "mcp.secret.GITHUB_TOKEN",
            "providers.openai.api_key",
            "providers.openai.key",
            "telegram.bot_token",
            "proxy.password",
            "push.vapid_private",
            "paths.data",
            "remote.listener.enabled",
            "devices.list",
            "a.credentials",
            "",
        ] {
            assert!(!is_syncable(key), "{key} should not sync");
        }
        for key in [
            "ui.theme",
            "ui.keybindings",
            "rules.allow_git_status",
            "schedule.nightly.owner",
            "agents.claude.model",
            "monkey.business",
        ] {
            assert!(is_syncable(key), "{key} should sync");
        }
    }

    #[test]
    fn local_writes_should_get_increasing_stamps_even_if_the_clock_steps_back() {
        let mut r = Replica::new(MachineId("a".into()));
        r.set("ui.theme", "dark".into(), 100).unwrap();
        let first = r.entries["ui.theme"].stamp.clone();
        r.set("ui.theme", "light".into(), 50).unwrap();
        let second = r.entries["ui.theme"].stamp.clone();
        assert!(second > first);
        assert_eq!(r.get("ui.theme"), Some(&Value::from("light")));
    }
}

//! File-backed exchange of the one saved theme. The window can write it while the engine
//! is stopped. Both writers lock the same sibling file across read, merge and replacement.

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use navak_core::appearance::{ThemeRecord, ThemeStamp, UiTheme, installation_uuid};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::sync::{MAX_DRIFT, MachineId, next_local_time};

/// A supported accent preference. System follows the accent on the receiving computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum Accent {
    /// The built-in Navak accent (formerly called navak on disk).
    Iris = 1,
    /// Teal.
    Teal = 2,
    /// Violet.
    Violet = 3,
    /// Green.
    Green = 4,
    /// Rose.
    Rose = 5,
    /// Follow this device's system accent.
    System = 6,
}

/// One of the supported neutral palettes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum Tint {
    /// The application's graphite neutrals.
    Graphite = 1,
    /// Neutral greys.
    Neutral = 2,
    /// Warm greys.
    Warm = 3,
}

/// One allowed appearance preference and its independent clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stamped<T> {
    /// Typed preference value.
    pub value: T,
    /// Time and author of the last change to this preference.
    pub stamp: ThemeStamp,
}

/// The only two additional fields a colour-sharing link may exchange.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Colors {
    /// Selected accent, if one has been saved.
    pub accent: Option<Stamped<Accent>>,
    /// Selected neutral palette, if one has been saved.
    pub tint: Option<Stamped<Tint>>,
}

trait Preference: Copy + Eq + Serialize + DeserializeOwned {
    const FIELD: &'static str;
    const CLOCK: &'static str;
    const PRESERVE_UNKNOWN: bool = true;
    fn parse(value: &Value) -> Option<Self> {
        Self::deserialize(value).ok()
    }
}
impl Preference for UiTheme {
    const FIELD: &'static str = "theme";
    const CLOCK: &'static str = "skiff_theme_clock";
    const PRESERVE_UNKNOWN: bool = false;
}
impl Preference for Accent {
    const FIELD: &'static str = "accent";
    const CLOCK: &'static str = "skiff_accent_clock";
    fn parse(value: &Value) -> Option<Self> {
        if value.as_str() == Some("navak") {
            Some(Self::Iris)
        } else {
            Self::deserialize(value).ok()
        }
    }
}
impl Preference for Tint {
    const FIELD: &'static str = "tint";
    const CLOCK: &'static str = "skiff_tint_clock";
}

/// A change from the local appearance controls. Fields absent from an edit stay untouched.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct LookEdit {
    /// A deliberate local theme choice.
    pub theme: Option<UiTheme>,
    /// A local accent name from the window.
    pub accent: Option<&'static str>,
    /// A local neutral tint name from the window.
    pub tint: Option<&'static str>,
}

/// The fixed file below this installation's data directory.
pub fn appearance_path(data: &Path) -> PathBuf {
    data.join("window").join("appearance.json")
}

/// A failure leaves the previous file in place.
#[derive(Debug, thiserror::Error)]
pub enum ThemeError {
    /// Local storage was unavailable.
    #[error("the appearance file is unavailable")]
    File(#[from] io::Error),
    /// A previous file or its metadata could not safely be edited.
    #[error("the appearance file is invalid")]
    InvalidFile,
    /// The database did not supply an installation UUID.
    #[error("invalid installation identifier")]
    InvalidInstallation,
    /// The operation would require a later unrepresentable clock.
    #[error("the theme clock is exhausted")]
    Exhausted,
    /// This stamp exceeds the ordinary replica clock drift allowance.
    #[error("the theme stamp is too far in the future")]
    Future,
    /// One stamp cannot describe two different choices.
    #[error("the theme stamp has a conflicting value")]
    Conflict,
}

/// The duplicate enum identifies a manual edit to the legacy theme field. That field is
/// the preference itself. No author means the window made a local edit before export.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileClock<T> {
    value: T,
    time: FileTime,
}
#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
struct FileTime {
    wall: u64,
    counter: u32,
    #[serde(default, deserialize_with = "optional_machine")]
    machine: Option<Uuid>,
}

fn optional_machine<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Uuid>, D::Error> {
    Option::<String>::deserialize(d)?
        .as_deref()
        .map(|value| {
            installation_uuid(value)
                .ok_or_else(|| serde::de::Error::custom("invalid installation UUID"))
        })
        .transpose()
}

impl<T: Preference> FileClock<T> {
    fn legacy(value: T) -> Self {
        Self {
            value,
            time: FileTime {
                wall: 0,
                counter: 0,
                machine: None,
            },
        }
    }

    fn local(value: T, previous: Option<FileTime>, now: u64) -> Result<Self, ThemeError> {
        let last = previous.map_or((0, 0), |c| (c.wall, c.counter));
        let (wall, counter) = next_local_time(last, now).map_err(|_| ThemeError::Exhausted)?;
        Ok(Self {
            value,
            time: FileTime {
                wall,
                counter,
                machine: None,
            },
        })
    }

    fn write(self, doc: &mut Map<String, Value>) {
        let metadata = doc.entry(T::CLOCK).or_insert_with(|| json!({}));
        if !metadata.is_object() {
            *metadata = json!({});
        }
        metadata[T::FIELD] = json!(self.value);
        metadata["wall"] = json!(self.time.wall);
        metadata["counter"] = json!(self.time.counter);
        if let Some(machine) = self.time.machine {
            metadata["machine"] = json!(machine);
        } else if let Some(fields) = metadata.as_object_mut() {
            fields.remove("machine");
        }
    }

    fn read(doc: &Map<String, Value>) -> Result<Option<Self>, ThemeError> {
        // A future local palette may have a clock format unknown to this build.
        // Leave both fields intact until the owner explicitly picks a supported value.
        if unknown_local::<T>(doc) {
            return Ok(None);
        }
        doc.get(T::CLOCK)
            .map(|raw| {
                let value = raw
                    .get(T::FIELD)
                    .and_then(T::parse)
                    .ok_or(ThemeError::InvalidFile)?;
                let time = FileTime::deserialize(raw).map_err(|_| ThemeError::InvalidFile)?;
                Ok(Self { value, time })
            })
            .transpose()
    }
}

fn unknown_local<T: Preference>(doc: &Map<String, Value>) -> bool {
    T::PRESERVE_UNKNOWN
        && doc
            .get(T::FIELD)
            .is_some_and(|value| T::parse(value).is_none())
}

fn remember<T: Preference>(
    doc: &mut Map<String, Value>,
    value: T,
    now: u64,
) -> Result<(), ThemeError> {
    // A manual choice supersedes even an unknown local enum. Its timestamp can
    // still be readable, and must order the new choice after already shared values.
    let prior = doc
        .get(T::CLOCK)
        .and_then(|raw| FileTime::deserialize(raw).ok());
    FileClock::local(value, prior, now)?.write(doc);
    doc.insert(T::FIELD.into(), json!(value));
    Ok(())
}

fn editable_clock<T: Preference>(doc: &Map<String, Value>, change: Option<&str>) -> bool {
    if unknown_local::<T>(doc) && change.is_some_and(|raw| T::parse(&json!(raw)).is_some()) {
        // Known values can be installed over an unfamiliar clock only after backing it up.
        return doc
            .get(T::CLOCK)
            .is_none_or(|raw| FileTime::deserialize(raw).is_ok());
    }
    FileClock::<T>::read(doc).is_ok()
}

fn repair_clock<T: Preference>(doc: &mut Map<String, Value>, fallback: Option<T>) {
    if FileClock::<T>::read(doc).is_err() {
        if let Some(value) = doc.get(T::FIELD).and_then(T::parse).or(fallback) {
            FileClock::legacy(value).write(doc);
        } else {
            doc.remove(T::CLOCK);
        }
    }
}

/// Persists local choices atomically. The window does not need a running engine.
pub fn edit(path: &Path, edit: LookEdit, now: u64) -> Result<(), ThemeError> {
    if edit == LookEdit::default() {
        return Ok(());
    }
    transaction(path, Origin::LocalEdit(edit), |doc| {
        if let Some(theme) = edit.theme {
            remember(doc, theme, now)?;
        }
        if let Some(accent) = edit.accent {
            let raw = json!(accent);
            if let Some(value) = Accent::parse(&raw) {
                remember(doc, value, now)?;
            }
            doc.insert(Accent::FIELD.into(), raw);
        }
        if let Some(tint) = edit.tint {
            let raw = json!(tint);
            if let Some(value) = Tint::parse(&raw) {
                remember(doc, value, now)?;
            }
            doc.insert(Tint::FIELD.into(), raw);
        }
        Ok(((), true))
    })
}

/// Reads or merges only the saved theme on behalf of the installation that owns this file.
pub fn exchange(
    path: &Path,
    installation: &MachineId,
    incoming: Option<ThemeRecord>,
    now: u64,
) -> Result<Option<ThemeRecord>, ThemeError> {
    let incoming = incoming.map(|r| Stamped {
        value: r.theme,
        stamp: r.stamp,
    });
    validate_stamp(incoming.map(|r| r.stamp), now)?;
    let machine = installation_uuid(&installation.0).ok_or(ThemeError::InvalidInstallation)?;
    transaction(path, Origin::Exchange, |doc| {
        let (result, changed) = merge(doc, machine, incoming, now)?;
        Ok((
            result.map(|r| ThemeRecord {
                theme: r.value,
                stamp: r.stamp,
            }),
            changed,
        ))
    })
}

/// Read or merge all three independently stamped choices in one file transaction.
/// The caller must have mutual approval for a colour-sharing link.
pub fn exchange_appearance(
    path: &Path,
    installation: &MachineId,
    theme: Option<ThemeRecord>,
    colors: Colors,
    now: u64,
) -> Result<(Option<ThemeRecord>, Colors), ThemeError> {
    for stamp in [
        theme.map(|r| r.stamp),
        colors.accent.map(|r| r.stamp),
        colors.tint.map(|r| r.stamp),
    ] {
        validate_stamp(stamp, now)?;
    }
    let machine = installation_uuid(&installation.0).ok_or(ThemeError::InvalidInstallation)?;
    transaction(path, Origin::Exchange, |doc| {
        let (theme, t) = merge(
            doc,
            machine,
            theme.map(|v| Stamped {
                value: v.theme,
                stamp: v.stamp,
            }),
            now,
        )?;
        let (accent, a) = merge(doc, machine, colors.accent, now)?;
        let (tint, n) = merge(doc, machine, colors.tint, now)?;
        Ok((
            (
                theme.map(|v| ThemeRecord {
                    theme: v.value,
                    stamp: v.stamp,
                }),
                Colors { accent, tint },
            ),
            t || a || n,
        ))
    })
}

fn validate_stamp(stamp: Option<ThemeStamp>, now: u64) -> Result<(), ThemeError> {
    if let Some(stamp) = stamp {
        if stamp.wall > now.saturating_add(MAX_DRIFT) {
            return Err(ThemeError::Future);
        }
        if installation_uuid(&stamp.machine.to_string()).is_none() {
            return Err(ThemeError::InvalidInstallation);
        }
    }
    Ok(())
}

fn merge<T: Preference>(
    doc: &mut Map<String, Value>,
    machine: Uuid,
    incoming: Option<Stamped<T>>,
    now: u64,
) -> Result<(Option<Stamped<T>>, bool), ThemeError> {
    let choice = doc.get(T::FIELD).and_then(T::parse);
    if T::PRESERVE_UNKNOWN && doc.contains_key(T::FIELD) && choice.is_none() {
        return Ok((None, false));
    }
    let clock = FileClock::<T>::read(doc)?;
    let current = if let Some(value) = choice {
        let c = match clock {
            Some(c) if c.value == value => c,
            Some(c) => FileClock::local(value, Some(c.time), now)?,
            None => FileClock::legacy(value),
        };
        Some(Stamped {
            value,
            stamp: ThemeStamp {
                wall: c.time.wall,
                counter: c.time.counter,
                machine: c.time.machine.unwrap_or(machine),
            },
        })
    } else {
        None
    };
    let chosen = match (current, incoming) {
        (Some(a), Some(b)) if a.stamp == b.stamp && a.value != b.value => {
            return Err(ThemeError::Conflict);
        }
        (Some(a), Some(b)) if b.stamp > a.stamp => Some(b),
        (None, b) => b,
        (a, _) => a,
    };
    let Some(record) = chosen else {
        return Ok((None, false));
    };
    let persisted = FileClock {
        value: record.value,
        time: FileTime {
            wall: record.stamp.wall,
            counter: record.stamp.counter,
            machine: Some(record.stamp.machine),
        },
    };
    let changed = clock != Some(persisted) || choice != Some(record.value);
    if changed {
        if choice != Some(record.value) {
            doc.insert(T::FIELD.into(), json!(record.value));
        }
        persisted.write(doc);
    }
    Ok((chosen, changed))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    LocalEdit(LookEdit),
    Exchange,
}

fn new_document() -> Map<String, Value> {
    Map::from_iter([("version".into(), json!(1))])
}

fn read_document(
    path: &Path,
    parent: &Path,
    origin: Origin,
) -> Result<Map<String, Value>, ThemeError> {
    let mut reader = match File::open(path) {
        Ok(file) => BufReader::new(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(new_document()),
        Err(error) => return Err(error.into()),
    };
    let local = match origin {
        Origin::LocalEdit(edit) => Some(edit),
        Origin::Exchange => None,
    };
    let damaged = match serde_json::from_reader(&mut reader) {
        Ok(doc)
            if local.is_none_or(|edit| {
                FileClock::<UiTheme>::read(&doc).is_ok()
                    && editable_clock::<Accent>(&doc, edit.accent)
                    && editable_clock::<Tint>(&doc, edit.tint)
            }) =>
        {
            return Ok(doc);
        }
        Ok(doc) => Some(doc),
        Err(error) if error.is_io() => return Err(io::Error::from(error).into()),
        Err(_) if local.is_some() => None,
        Err(_) => return Err(ThemeError::InvalidFile),
    };
    // Only a deliberate local choice repairs the file. Finish a unique sibling backup
    // before replacing anything, including a malformed clock in an otherwise valid object.
    reader.rewind()?;
    let mut backup = tempfile::Builder::new()
        .prefix("appearance-damaged-")
        .suffix(".json")
        .tempfile_in(parent)?;
    io::copy(&mut reader, &mut backup)?;
    backup.as_file().sync_all()?;
    backup.keep().map_err(|error| error.error)?;
    if let Some(mut doc) = damaged {
        repair_clock::<UiTheme>(&mut doc, Some(UiTheme::System));
        repair_clock::<Accent>(&mut doc, None);
        repair_clock::<Tint>(&mut doc, None);
        Ok(doc)
    } else {
        Ok(new_document())
    }
}

fn transaction<T>(
    path: &Path,
    origin: Origin,
    op: impl FnOnce(&mut Map<String, Value>) -> Result<(T, bool), ThemeError>,
) -> Result<T, ThemeError> {
    let parent = path.parent().ok_or(ThemeError::InvalidFile)?;
    std::fs::create_dir_all(parent)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent.join("appearance.lock"))?;
    lock.lock()?;
    let mut doc = read_document(path, parent, origin)?;
    let (result, changed) = op(&mut doc)?;
    if changed {
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(
            serde_json::to_string(&doc)
                .map_err(|_| ThemeError::InvalidFile)?
                .as_bytes(),
        )?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|err| err.error)?;
    }
    Ok(result)
}

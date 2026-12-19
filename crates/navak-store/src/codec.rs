//! Text forms of the model enums as stored in the database.
//!
//! They are the snake_case names serde uses, so a row reads the same in SQL,
//! in JSON over IPC and in logs. A test pins them to serde's output.

use navak_core::model::{
    AgentKind, DeliveryMode, QueueStatus, SessionClass, SessionOrigin, SessionState,
};
use navak_core::provider::ProviderId;
use rusqlite::Row;
use rusqlite::types::{FromSqlError, Type};

/// An enum with a fixed text form in the database.
pub(crate) trait Stored: Sized + Copy + 'static {
    /// Every variant, for tests and for validation messages.
    const ALL: &'static [Self];

    /// The stored text.
    fn as_db(self) -> &'static str;

    /// Parses the stored text.
    fn from_db(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|v| v.as_db() == text)
    }
}

impl Stored for AgentKind {
    const ALL: &'static [Self] = &[Self::Claude, Self::Codex];

    fn as_db(self) -> &'static str {
        self.as_str()
    }

    /// Any agent id: an ACP agent's sessions are stored under its own id.
    fn from_db(text: &str) -> Option<Self> {
        AgentKind::parse(text).ok()
    }
}

impl Stored for SessionState {
    const ALL: &'static [Self] = &[
        Self::Asleep,
        Self::Waking,
        Self::Active,
        Self::Idle,
        Self::Failed,
    ];

    fn as_db(self) -> &'static str {
        match self {
            Self::Asleep => "asleep",
            Self::Waking => "waking",
            Self::Active => "active",
            Self::Idle => "idle",
            Self::Failed => "failed",
        }
    }
}

impl Stored for SessionClass {
    const ALL: &'static [Self] = &[Self::Interactive, Self::Background];

    fn as_db(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Background => "background",
        }
    }
}

impl Stored for SessionOrigin {
    const ALL: &'static [Self] = &[Self::Navak, Self::Imported];

    fn as_db(self) -> &'static str {
        match self {
            Self::Navak => "navak",
            Self::Imported => "imported",
        }
    }
}

impl Stored for QueueStatus {
    const ALL: &'static [Self] = &[
        Self::Queued,
        Self::Sending,
        Self::Done,
        Self::Interrupted,
        Self::Cancelled,
    ];

    fn as_db(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sending => "sending",
            Self::Done => "done",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }
}

impl Stored for DeliveryMode {
    const ALL: &'static [Self] = &[Self::AfterTurn, Self::Steer];

    fn as_db(self) -> &'static str {
        match self {
            Self::AfterTurn => "after_turn",
            Self::Steer => "steer",
        }
    }
}

/// Reads an enum column, turning unknown text into a conversion error rather
/// than a panic or a silent default: an unknown value means a newer or corrupt
/// database, and the caller should hear about it.
pub(crate) fn column<T: Stored>(row: &Row<'_>, idx: usize) -> rusqlite::Result<T> {
    let text: String = row.get(idx)?;
    T::from_db(&text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            idx,
            Type::Text,
            Box::new(FromSqlError::Other(
                format!("unknown value {text:?}").into(),
            )),
        )
    })
}

/// Reads a nullable provider id column. Text that is not a provider id is a conversion
/// error, never "no provider": reading it as the built-in provider would run a session
/// meant for another company's API on the user's own subscription, or the other way.
pub(crate) fn provider_column(row: &Row<'_>, idx: usize) -> rusqlite::Result<Option<ProviderId>> {
    let Some(text) = row.get::<_, Option<String>>(idx)? else {
        return Ok(None);
    };
    ProviderId::parse(&text)
        .map(Some)
        .map_err(|err| rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(err)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;

    fn assert_matches_serde<T: Stored + Serialize>() {
        for value in T::ALL {
            let json = serde_json::to_string(value).unwrap();
            assert_eq!(json, format!("\"{}\"", value.as_db()));
        }
    }

    #[test]
    fn stored_names_should_match_serde_names() {
        assert_matches_serde::<AgentKind>();
        assert_matches_serde::<SessionState>();
        assert_matches_serde::<SessionClass>();
        assert_matches_serde::<SessionOrigin>();
        assert_matches_serde::<QueueStatus>();
        assert_matches_serde::<DeliveryMode>();
    }

    #[test]
    fn from_db_should_reject_unknown_text() {
        assert_eq!(SessionState::from_db("sleeping"), None);
    }
}

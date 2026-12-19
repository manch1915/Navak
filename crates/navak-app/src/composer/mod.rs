//! The message field without its look: the model the view of the field
//! keeps in step with its text input.
//!
//! - [`buffer`]: the text, the caret and selection, and chips that the caret
//!   and deletion treat as one character.
//! - [`trigger`]: the open `@` or `/` query before the caret, the one a menu
//!   would complete.
//! - [`attach`]: attachments and the states they pass on their way to the
//!   engine.
//! - [`keys`]: which key does what, as data.
//! - [`send`]: what `Enter` does in each state of the session, and what goes
//!   to `sessions.send`.
//! - [`draft`]: a snapshot of the field as JSON, for a draft file.
//!
//! - [`menu`]: the menu at the caret for `/` and `@`, with
//!   [`commands`] (its items from `commands.list`), [`files`] (the file
//!   index behind `@`) and [`fuzzy`] (the matching both use).
//!
//! - [`upload`]: what a file, a picture or a long paste becomes before it
//!   goes to the engine; [`store`]: the drafts file; [`history`]: `Up` and
//!   `Down` through the session's sent messages.
//!
//! - [`desk`]: the field across sessions: each session's draft and notice,
//!   and the one message on its way.
//!
//! [`Composer`] holds the field of the open session; [`desk::Desk`] keeps it
//! together with the drafts of the others and the message on its way, so an
//! answer finds its draft wherever the user has gone since.
//!
//! Nothing here knows GPUI; the view lives in [`crate::composer_view`].

pub mod attach;
pub mod buffer;
pub mod commands;
pub mod desk;
pub mod draft;
pub mod files;
pub mod fuzzy;
pub mod history;
#[cfg(test)]
mod keeping_tests;
pub mod keys;
pub mod menu;
pub mod send;
pub mod store;
#[cfg(test)]
mod tests;
pub mod trigger;
pub mod upload;
pub mod uploads;

pub use attach::{Attachment, AttachmentId, AttachmentKind, AttachmentStatus, Attachments};
pub use buffer::{Buffer, Chip, ChipKind};
pub use desk::{Answered, Desk, Notice};
pub use draft::{Draft, DraftError};
pub use keys::{EnterDuringTurn, KeyAction};
pub use menu::{Follow, Menu, MenuItem, MenuKey, MenuNote, MenuStatus, Popup};
pub use send::{Decision, Hold, Outgoing, Phase, Press};
pub use trigger::{Query, TriggerKind};

/// The field of one session: its text, attachments and setting.
#[derive(Clone, Debug, Default)]
pub struct Composer {
    buffer: Buffer,
    attachments: Attachments,
    enter_during_turn: EnterDuringTurn,
}

impl Composer {
    /// An empty field.
    pub fn new() -> Self {
        Self::default()
    }

    /// The text.
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// The text, to change.
    pub fn buffer_mut(&mut self) -> &mut Buffer {
        &mut self.buffer
    }

    /// The attachments.
    pub fn attachments(&self) -> &Attachments {
        &self.attachments
    }

    /// The attachments, to change.
    pub fn attachments_mut(&mut self) -> &mut Attachments {
        &mut self.attachments
    }

    /// What `Enter` does while a turn runs.
    pub fn enter_during_turn(&self) -> EnterDuringTurn {
        self.enter_during_turn
    }

    /// Sets what `Enter` does while a turn runs.
    pub fn set_enter_during_turn(&mut self, setting: EnterDuringTurn) {
        self.enter_during_turn = setting;
    }

    /// The open `@` or `/` query before the caret.
    pub fn query(&self) -> Option<Query> {
        trigger::query_at(self.buffer.text(), self.buffer.caret(), self.buffer.chips())
    }

    /// What would be sent now.
    pub fn outgoing(&self) -> Result<Outgoing, Hold> {
        send::outgoing(&self.buffer, &self.attachments)
    }

    /// Empties the text and the attachments: the message went.
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.attachments.clear();
    }

    /// A snapshot of the field.
    pub fn draft(&self) -> Draft {
        Draft {
            text: self.buffer.text().to_owned(),
            anchor: self.buffer.anchor(),
            head: self.buffer.caret(),
            chips: self.buffer.chips().to_vec(),
            attachments: self.attachments.items().to_vec(),
            sent: None,
        }
    }

    /// Puts a snapshot back. Positions and chips that do not fit the text
    /// are put right; an upload under way comes back waiting.
    pub fn restore(&mut self, draft: Draft) {
        self.buffer
            .set(draft.text, draft.anchor, draft.head, draft.chips);
        let items = draft
            .attachments
            .into_iter()
            .map(|mut item| {
                if matches!(item.status, AttachmentStatus::Uploading { .. }) {
                    item.status = AttachmentStatus::Waiting;
                }
                item
            })
            .collect();
        self.attachments.restore(items);
    }
}

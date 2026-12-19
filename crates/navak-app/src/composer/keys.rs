//! The keys of the message field as data: which key does what, and where
//! the binding lives. The view binds from this table, and the command
//! palette and `docs/KEYS.md` will read it, so one table says it for all.

/// What a key does in the message field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyAction {
    /// Send the message; while a turn runs, what
    /// [`EnterDuringTurn`] says.
    Send,
    /// A new line in the message.
    NewLine,
    /// Into the running turn (after its current tool call); in an idle
    /// session, send.
    Steer,
    /// In an empty field, give focus to the feed.
    LeaveToFeed,
    /// Focus to the next region: panel, feed, field.
    NextRegion,
    /// Focus to the previous region.
    PreviousRegion,
    /// Copy the selected text of the field.
    Copy,
    /// Select the whole text of the field.
    SelectAll,
    /// Paste.
    Paste,
    /// Take the last attachment off the message.
    RemoveAttachment,
}

/// Who binds a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundBy {
    /// The text field of the component library, in its own context.
    Library,
    /// The message field's view, in [`FIELD_CONTEXT`].
    Field,
    /// The window, from anywhere in it.
    Window,
}

/// The key context of the message field's wrapper.
pub const FIELD_CONTEXT: &str = "Composer";

/// `F6`: the next region. The feed binds it, from this constant.
pub const NEXT_REGION: &str = "f6";
/// `Shift+F6`: the previous region.
pub const PREVIOUS_REGION: &str = "shift-f6";

/// One row of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEntry {
    /// Keystrokes as GPUI writes them (`ctrl-enter`).
    pub keys: &'static str,
    /// What they do.
    pub action: KeyAction,
    /// Who binds them.
    pub bound_by: BoundBy,
}

/// Every key of the message field.
pub const KEYS: &[KeyEntry] = &[
    KeyEntry {
        keys: "enter",
        action: KeyAction::Send,
        bound_by: BoundBy::Library,
    },
    KeyEntry {
        keys: "shift-enter",
        action: KeyAction::NewLine,
        bound_by: BoundBy::Library,
    },
    KeyEntry {
        keys: "ctrl-enter",
        action: KeyAction::Steer,
        bound_by: BoundBy::Library,
    },
    KeyEntry {
        keys: "escape",
        action: KeyAction::LeaveToFeed,
        bound_by: BoundBy::Library,
    },
    KeyEntry {
        keys: NEXT_REGION,
        action: KeyAction::NextRegion,
        bound_by: BoundBy::Window,
    },
    KeyEntry {
        keys: PREVIOUS_REGION,
        action: KeyAction::PreviousRegion,
        bound_by: BoundBy::Window,
    },
    KeyEntry {
        keys: "ctrl-c",
        action: KeyAction::Copy,
        bound_by: BoundBy::Library,
    },
    KeyEntry {
        keys: "ctrl-a",
        action: KeyAction::SelectAll,
        bound_by: BoundBy::Library,
    },
    KeyEntry {
        keys: "ctrl-v",
        action: KeyAction::Paste,
        bound_by: BoundBy::Library,
    },
    KeyEntry {
        keys: "ctrl-shift-backspace",
        action: KeyAction::RemoveAttachment,
        bound_by: BoundBy::Field,
    },
];

/// The action of `keys`, if the field has one.
pub fn action_for(keys: &str) -> Option<KeyAction> {
    KEYS.iter()
        .find(|entry| entry.keys == keys)
        .map(|entry| entry.action)
}

/// The keys of `action`, the first if several.
pub fn keys_for(action: KeyAction) -> Option<&'static str> {
    KEYS.iter()
        .find(|entry| entry.action == action)
        .map(|entry| entry.keys)
}

/// What `Enter` does while a turn runs: a setting, because people come
/// with either habit (Claude Code and Zed queue, Codex steers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EnterDuringTurn {
    /// Wait for the turn to end and start a turn of its own; `Ctrl+Enter`
    /// steers.
    #[default]
    Queue,
    /// Go into the running turn; `Ctrl+Enter` queues.
    Steer,
}

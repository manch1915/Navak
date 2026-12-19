//! What a press of `Enter` does, from the state of the session and of the
//! field, and what goes to `sessions.send`.

use navak_core::model::{DeliveryMode, SessionState};

use super::attach::Attachments;
use super::buffer::{Buffer, Chip, ChipKind};
use super::keys::EnterDuringTurn;
use navak_ipc::PreviewPickedElement;

/// The state of the session the field writes to, as the field sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No session is open.
    NoSession,
    /// The link to the engine is down.
    Offline,
    /// The agent waits for a message.
    Idle,
    /// A turn runs, or the agent is starting to take a message.
    Turn,
    /// No process: a message wakes the session.
    Asleep,
    /// The last start failed: a message tries again.
    Failed,
}

impl Phase {
    /// The phase of a session in `state` while the link is up.
    pub fn of(state: SessionState) -> Self {
        match state {
            SessionState::Asleep => Self::Asleep,
            SessionState::Waking | SessionState::Active => Self::Turn,
            SessionState::Idle => Self::Idle,
            SessionState::Failed => Self::Failed,
        }
    }
}

/// Which send key was pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// `Enter`.
    Enter,
    /// `Ctrl+Enter`.
    CtrlEnter,
}

/// Why a press sends nothing. The text stays in the field in every case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// Nothing but whitespace, and no attachments.
    Empty,
    /// No session is open.
    NoSession,
    /// No link to the engine.
    Offline,
    /// The previous message has not been answered yet.
    Sending,
    /// An attachment is still on its way.
    AttachmentsPending,
    /// An attachment was refused: remove it first.
    AttachmentRefused,
    /// Longer than one message to the engine can carry.
    TooLong,
    /// The draft already has the maximum number of selected page elements.
    TooManyPicks,
    /// The previous attempt of this very text may have reached the engine;
    /// the next press sends it again.
    Unconfirmed,
}

/// The most a message's text may take once encoded for the engine: one
/// frame of the protocol less room for the rest of the request.
pub const MESSAGE_LIMIT_BYTES: usize = navak_ipc::DEFAULT_MAX_FRAME_BYTES - 64 * 1024;

/// Bytes `text` takes as a JSON string, quotes left out.
pub fn encoded_len(text: &str) -> usize {
    text.chars()
        .map(|c| match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8(),
        })
        .sum()
}

/// What a press does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Send now.
    Send {
        /// After the running turn or into it.
        delivery: DeliveryMode,
        /// Whether sending starts the agent (a sleeping or failed session).
        wakes: bool,
    },
    /// Send nothing.
    Hold(Hold),
}

/// What goes to `sessions.send`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    /// The text without leading and trailing whitespace. Chips are already
    /// in it as the agent reads them (`@path`, `/name`).
    pub text: String,
    /// The engine's ids of the attachments.
    pub attachments: Vec<String>,
    /// Native page selections in their order in the buffer.
    pub picks: Vec<PreviewPickedElement>,
}

pub(super) fn selected_elements(chips: &[Chip]) -> impl Iterator<Item = &PreviewPickedElement> {
    chips.iter().filter_map(|chip| match &chip.kind {
        ChipKind::PageElement(element) => Some(element),
        _ => None,
    })
}

impl Outgoing {
    pub(super) fn matches_buffer(&self, text: &str, chips: &[Chip]) -> bool {
        self.text == text.trim() && selected_elements(chips).eq(&self.picks)
    }
}

/// What would be sent from `buffer` and `attachments` now.
pub fn outgoing(buffer: &Buffer, attachments: &Attachments) -> Result<Outgoing, Hold> {
    if attachments.any_refused() {
        return Err(Hold::AttachmentRefused);
    }
    let ids = attachments.ready_ids().ok_or(Hold::AttachmentsPending)?;
    let text = buffer.text().trim();
    if text.is_empty() && ids.is_empty() {
        return Err(Hold::Empty);
    }
    // Checked here, not by the encoder: an encoding that fails on the way
    // out would cost the connection every other view uses.
    if text.len() > MESSAGE_LIMIT_BYTES / 6 && encoded_len(text) > MESSAGE_LIMIT_BYTES {
        return Err(Hold::TooLong);
    }
    let picks: Vec<_> = selected_elements(buffer.chips())
        .take(navak_core::preview::MAX_PICKED_ELEMENTS + 1)
        .cloned()
        .collect();
    if picks.len() > navak_core::preview::MAX_PICKED_ELEMENTS {
        return Err(Hold::TooManyPicks);
    }
    Ok(Outgoing {
        picks,
        text: text.to_owned(),
        attachments: ids,
    })
}

/// What a press of `press` does in `phase`, with `outgoing` ready (or
/// not) and a message possibly still unanswered (`sending`).
pub fn decide(
    phase: Phase,
    press: Press,
    setting: EnterDuringTurn,
    sending: bool,
    outgoing: &Result<Outgoing, Hold>,
) -> Decision {
    match phase {
        Phase::NoSession => return Decision::Hold(Hold::NoSession),
        Phase::Offline => return Decision::Hold(Hold::Offline),
        _ => {}
    }
    if sending {
        return Decision::Hold(Hold::Sending);
    }
    let outgoing = match outgoing {
        Ok(outgoing) => outgoing,
        Err(hold) => return Decision::Hold(*hold),
    };
    let steer = matches!(
        (phase, press, setting),
        (Phase::Turn, Press::Enter, EnterDuringTurn::Steer)
            | (Phase::Turn, Press::CtrlEnter, EnterDuringTurn::Queue)
    );
    // The engine refuses to steer a command: it waits for the turn.
    let steer = steer && !outgoing.text.starts_with('/');
    Decision::Send {
        delivery: if steer {
            DeliveryMode::Steer
        } else {
            DeliveryMode::AfterTurn
        },
        wakes: matches!(phase, Phase::Asleep | Phase::Failed),
    }
}

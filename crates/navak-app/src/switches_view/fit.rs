//! How much of the switches' words fit in the field's row.
//!
//! In a narrow window with a panel open the row has less room than its
//! chips need. It gives words up in steps: first the agent's chip drops the
//! agent's name and keeps its mark, then the mode and the MCP profile keep
//! only their icons. Every name stays in its chip's tooltip. The row is
//! measured after each layout; the decision is [`next`], without a window.

use std::cell::Cell;
use std::rc::Rc;

use crate::switches::Switch;

/// How many words the row shows, from all of them to the fewest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Room {
    /// Every chip with its words.
    #[default]
    Full,
    /// The agent's chip keeps its mark alone.
    NoAgentName,
    /// The mode and the profile keep their icons alone as well.
    IconsOnly,
}

impl Room {
    const ALL: [Room; 3] = [Room::Full, Room::NoAgentName, Room::IconsOnly];

    fn index(self) -> usize {
        match self {
            Room::Full => 0,
            Room::NoAgentName => 1,
            Room::IconsOnly => 2,
        }
    }

    /// Whether the agent's chip shows the agent's name.
    pub fn agent_named(self) -> bool {
        self == Room::Full
    }

    /// Whether the mode and the profile show their words.
    pub fn settings_named(self) -> bool {
        self != Room::IconsOnly
    }
}

/// Whether `switch` shows its words in a row with `room`; `dangerous` is a
/// session in a mode that lets the agent run anything without asking. The
/// word of such a mode never goes: an icon alone would read like any safe
/// mode.
pub fn shows_words(room: Room, switch: Switch, dangerous: bool) -> bool {
    match switch {
        Switch::Agent => room.agent_named(),
        Switch::Mode => dangerous || room.settings_named(),
        Switch::Mcp => room.settings_named(),
        Switch::Model => true,
    }
}

/// Whether the mark of a session's custom provider shows its words; with
/// less room it keeps its icon alone, as the mode and the profile do.
pub fn provider_named(room: Room) -> bool {
    room.settings_named()
}

/// Whether `switch` may shorten its words with an ellipsis: the model's
/// chip, once nothing else is left to give up. Before that the chips keep
/// their width, so the row's measure sees an overflow and takes a step.
pub fn shortens(room: Room, switch: Switch) -> bool {
    switch == Switch::Model && room == Room::IconsOnly
}

/// How the mode's chip reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeTone {
    /// A mode that asks before it acts, or only edits.
    Plain,
    /// A mode that lets the agent run anything without asking: a warning
    /// icon and the warning colour.
    Warning,
}

/// The tone of the mode's chip for a session `dangerous` or not.
pub fn mode_tone(dangerous: bool) -> ModeTone {
    if dangerous {
        ModeTone::Warning
    } else {
        ModeTone::Plain
    }
}

/// What the last layouts of the row told.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fit {
    /// How many words the row shows now.
    pub room: Room,
    /// The width the chips needed at each step, measured when the row
    /// showed it.
    pub needed_px: [Option<f32>; 3],
}

/// The fit shared between the render and the row's layout callback.
pub type SharedFit = Rc<Cell<Fit>>;

/// The fit after a layout of a row `row_px` wide that left `free_px` of
/// room (negative: the chips overflow by that much).
///
/// An overflowing row gives up the next words. A row with room takes the
/// previous words back only when the width they needed, measured when they
/// showed, fits whole, so the row never flips between two steps on one
/// width.
pub fn next(fit: Fit, row_px: f32, free_px: f32) -> Fit {
    let mut needed_px = fit.needed_px;
    let at = fit.room.index();
    needed_px[at] = Some(row_px - free_px);
    let room = if free_px < 0. {
        Room::ALL.get(at + 1).copied().unwrap_or(fit.room)
    } else {
        match at.checked_sub(1) {
            Some(before) if needed_px[before].is_some_and(|needed| needed <= row_px) => {
                Room::ALL[before]
            }
            _ => fit.room,
        }
    };
    Fit { room, needed_px }
}

/// The room left in a row `row_px` wide whose children span `span_px` from
/// the first one's start to the last one's end, with a spacer that grew to
/// `spacer_px` from its least `spacer_min_px`.
pub fn free_room(row_px: f32, span_px: f32, spacer_px: f32, spacer_min_px: f32) -> f32 {
    (row_px - span_px) + (spacer_px - spacer_min_px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_mark_keeps_its_icon_alone_in_the_narrowest_row() {
        assert!(provider_named(Room::Full));
        assert!(provider_named(Room::NoAgentName));
        assert!(!provider_named(Room::IconsOnly));
    }

    #[test]
    fn an_overflowing_row_gives_up_words_one_step_at_a_time() {
        let fit = next(Fit::default(), 400., 40.);
        assert_eq!(fit.room, Room::Full);
        assert_eq!(fit.needed_px[0], Some(360.));
        let fit = next(fit, 300., -60.);
        assert_eq!(fit.room, Room::NoAgentName);
        let fit = next(fit, 300., -10.);
        assert_eq!(fit.room, Room::IconsOnly);
        // The last step stays, however narrow.
        assert_eq!(next(fit, 200., -50.).room, Room::IconsOnly);
    }

    #[test]
    fn words_come_back_only_when_they_fit_whole() {
        let fit = Fit {
            room: Room::NoAgentName,
            needed_px: [Some(360.), None, None],
        };
        // 340 wide: the name needed 360.
        assert_eq!(next(fit, 340., 50.).room, Room::NoAgentName);
        let back = next(fit, 360., 84.);
        assert_eq!(back.room, Room::Full);
        // Back on exactly that width, the row does not overflow: it stays.
        assert_eq!(next(back, 360., 0.).room, Room::Full);
    }

    #[test]
    fn only_the_full_row_names_the_agent_and_only_the_last_step_hides_the_settings() {
        assert!(Room::Full.agent_named() && Room::Full.settings_named());
        assert!(!Room::NoAgentName.agent_named() && Room::NoAgentName.settings_named());
        assert!(!Room::IconsOnly.agent_named() && !Room::IconsOnly.settings_named());
    }

    #[test]
    fn a_dangerous_mode_keeps_its_word_at_every_step() {
        for room in Room::ALL {
            assert!(shows_words(room, Switch::Mode, true), "{room:?}");
        }
        // A safe mode gives it up with the profile.
        assert!(!shows_words(Room::IconsOnly, Switch::Mode, false));
        assert!(!shows_words(Room::IconsOnly, Switch::Mcp, true));
        assert!(!shows_words(Room::NoAgentName, Switch::Agent, true));
        assert!(shows_words(Room::IconsOnly, Switch::Model, false));
    }

    #[test]
    fn only_the_model_shortens_and_only_at_the_last_step() {
        assert!(shortens(Room::IconsOnly, Switch::Model));
        assert!(!shortens(Room::NoAgentName, Switch::Model));
        assert!(!shortens(Room::Full, Switch::Model));
        assert!(!shortens(Room::IconsOnly, Switch::Mode));
    }

    #[test]
    fn only_a_dangerous_mode_reads_as_a_warning() {
        assert_eq!(mode_tone(true), ModeTone::Warning);
        assert_eq!(mode_tone(false), ModeTone::Plain);
    }

    #[test]
    fn the_room_left_counts_the_grown_spacer_and_the_overflow() {
        // The chips fit: the row is full and the spacer grew by 50.
        assert_eq!(free_room(400., 400., 58., 8.), 50.);
        // They overflow by 30: the spacer is at its least.
        assert_eq!(free_room(400., 430., 8., 8.), -30.);
    }
}

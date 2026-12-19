//! The keys of the switches under the message field as data, like the
//! field's own table ([`crate::composer::keys`]): the view binds from it,
//! and the command palette and `docs/KEYS.md` will read it.
//!
//! The opening keys follow Claude Desktop where they can (`E` effort, `M`
//! mode). Desktop's `I` for the model is the component library's inspector
//! (`Ctrl+Shift+I`, bound everywhere), so the model takes `L`; `Ctrl+Shift+A`
//! is the panel's archive, so the agent takes `G`; the MCP profile takes `S`
//! for servers.

use super::Switch;

/// What a key does with the switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SwitchKey {
    /// Open the menu of a switch.
    Open(Switch),
    /// Open the model menu at its effort levels.
    OpenEffort,
    /// The next row of the open menu.
    Next,
    /// The previous row.
    Previous,
    /// Choose the row.
    Pick,
    /// Close the menu; focus goes back to the field.
    Close,
}

/// Where a key is bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyScope {
    /// In the message field and in an open menu.
    FieldAndMenu,
    /// In an open menu only.
    Menu,
}

/// The key context of an open menu of the switches.
pub const MENU_CONTEXT: &str = "Switches";

/// One row of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEntry {
    /// Keystrokes as GPUI writes them.
    pub keys: &'static str,
    /// What they do.
    pub action: SwitchKey,
    /// Where they are bound.
    pub scope: KeyScope,
}

/// Every key of the switches.
pub const KEYS: &[KeyEntry] = &[
    KeyEntry {
        keys: "ctrl-shift-g",
        action: SwitchKey::Open(Switch::Agent),
        scope: KeyScope::FieldAndMenu,
    },
    KeyEntry {
        keys: "ctrl-shift-l",
        action: SwitchKey::Open(Switch::Model),
        scope: KeyScope::FieldAndMenu,
    },
    KeyEntry {
        keys: "ctrl-shift-e",
        action: SwitchKey::OpenEffort,
        scope: KeyScope::FieldAndMenu,
    },
    KeyEntry {
        keys: "ctrl-shift-m",
        action: SwitchKey::Open(Switch::Mode),
        scope: KeyScope::FieldAndMenu,
    },
    KeyEntry {
        keys: "ctrl-shift-s",
        action: SwitchKey::Open(Switch::Mcp),
        scope: KeyScope::FieldAndMenu,
    },
    KeyEntry {
        keys: "down",
        action: SwitchKey::Next,
        scope: KeyScope::Menu,
    },
    KeyEntry {
        keys: "up",
        action: SwitchKey::Previous,
        scope: KeyScope::Menu,
    },
    KeyEntry {
        keys: "enter",
        action: SwitchKey::Pick,
        scope: KeyScope::Menu,
    },
    KeyEntry {
        keys: "space",
        action: SwitchKey::Pick,
        scope: KeyScope::Menu,
    },
    KeyEntry {
        keys: "escape",
        action: SwitchKey::Close,
        scope: KeyScope::Menu,
    },
];

/// The first keys of `action`.
pub fn keys_for(action: SwitchKey) -> Option<&'static str> {
    KEYS.iter()
        .find(|entry| entry.action == action)
        .map(|entry| entry.keys)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_switch_opens_from_the_keyboard() {
        for switch in Switch::ALL {
            assert!(keys_for(SwitchKey::Open(switch)).is_some(), "{switch:?}");
        }
        assert!(keys_for(SwitchKey::OpenEffort).is_some());
    }

    #[test]
    fn no_keys_are_bound_twice_in_one_scope() {
        let mut seen = HashSet::new();
        for entry in KEYS {
            assert!(seen.insert((entry.keys, entry.scope)), "{}", entry.keys);
        }
    }

    #[test]
    fn the_opening_keys_leave_the_fields_and_panels_keys_alone() {
        let field: Vec<&str> = crate::composer::keys::KEYS
            .iter()
            .map(|entry| entry.keys)
            .collect();
        for entry in KEYS
            .iter()
            .filter(|entry| entry.scope == KeyScope::FieldAndMenu)
        {
            assert!(!field.contains(&entry.keys), "{}", entry.keys);
            // The panel archives with Ctrl+Shift+A from anywhere; the
            // component library opens its inspector with Ctrl+Shift+I.
            assert_ne!(entry.keys, "ctrl-shift-a");
            assert_ne!(entry.keys, "ctrl-shift-i");
        }
    }
}

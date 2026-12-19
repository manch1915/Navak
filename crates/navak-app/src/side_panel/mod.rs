//! The right-hand panel of the window: one host for the browser runtime, MCP servers
//! ([`crate::mcp_panel`]) and resources ([`crate::resources`]).
//!
//! The host decides what shows; the tabs' models decide what to ask the
//! engine. Closed, the panel draws nothing, runs no timer and keeps no
//! snapshot: only the MCP list read once per connection stays, for the
//! status bar.
//!
//! This module is the host's model and its keys, without GPUI; the view is
//! [`view::SidePanelView`].

pub mod cards;
pub(crate) mod preview;
pub mod probe;
pub mod strings;
pub mod view;

/// A tab of the panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tab {
    /// MCP servers.
    #[default]
    Mcp,
    /// Memory and processes.
    Resources,
    /// Embedded browser.
    Browser,
}

/// What showing a tab changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Nothing: it already showed so.
    None,
    /// The panel opened on this tab.
    Opened(Tab),
    /// The panel moved from one tab to another.
    Switched {
        /// The tab that no longer shows.
        from: Tab,
        /// The tab that shows now.
        to: Tab,
    },
    /// The panel closed; this tab showed.
    Closed(Tab),
}

/// Whether the panel shows and which tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SidePanel {
    open: bool,
    tab: Tab,
}

impl SidePanel {
    /// Closed, MCP the tab it opens on.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the panel shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The tab that shows, or would when the panel opens.
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The tab that shows now, if the panel does.
    pub fn shown(&self) -> Option<Tab> {
        self.open.then_some(self.tab)
    }

    /// Opens the panel on its last tab, or closes it.
    pub fn toggle(&mut self) -> Change {
        if self.open {
            self.close()
        } else {
            self.open = true;
            Change::Opened(self.tab)
        }
    }

    /// The key of `tab`: shows it, or closes the panel when it already
    /// shows that tab.
    pub fn press_tab(&mut self, tab: Tab) -> Change {
        if self.shown() == Some(tab) {
            return self.close();
        }
        self.show(tab)
    }

    /// Shows `tab`, opening the panel if needed.
    pub fn show(&mut self, tab: Tab) -> Change {
        match self.shown() {
            Some(shown) if shown == tab => Change::None,
            Some(from) => {
                self.tab = tab;
                Change::Switched { from, to: tab }
            }
            None => {
                self.open = true;
                self.tab = tab;
                Change::Opened(tab)
            }
        }
    }

    /// Closes the panel.
    pub fn close(&mut self) -> Change {
        if !self.open {
            return Change::None;
        }
        self.open = false;
        Change::Closed(self.tab)
    }
}

/// What a key does with the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelKey {
    /// Open on the last tab, or close.
    Toggle,
    /// Show a tab, or close when it shows.
    Show(Tab),
    /// The next row.
    Next,
    /// The previous row.
    Previous,
    /// Open a row (journal, processes).
    Open,
    /// Close a row.
    Collapse,
    /// Open or close a row.
    Expand,
    /// Restart the server.
    Restart,
    /// Stop the server.
    Stop,
    /// Release the server's lease.
    Release,
    /// Preview the MCP servers to import from Claude Code.
    PreviewImport,
    /// Open account connections from the MCP panel.
    Connections,
    /// Put the session to sleep.
    Sleep,
    /// Kill the session (asks first).
    Kill,
    /// The next order of the resources.
    Sort,
    /// Close the panel; focus goes back.
    Close,
}

/// Where a key is bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyScope {
    /// Anywhere in the window.
    Window,
    /// While the panel holds focus.
    Panel,
}

/// The key context of the panel.
pub const PANEL_CONTEXT: &str = "SidePanel";

/// One row of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEntry {
    /// Keystrokes as GPUI writes them.
    pub keys: &'static str,
    /// What they do.
    pub action: PanelKey,
    /// Where they are bound.
    pub scope: KeyScope,
}

/// Every key of the panel. `Ctrl+Alt+B` toggles a right-hand panel in VS
/// Code and Zed; `M` is for MCP, `U` for usage. None of them is a key of
/// the field, the session panel or the component library.
pub const KEYS: &[KeyEntry] = &[
    KeyEntry {
        keys: "ctrl-alt-b",
        action: PanelKey::Toggle,
        scope: KeyScope::Window,
    },
    KeyEntry {
        keys: "ctrl-alt-m",
        action: PanelKey::Show(Tab::Mcp),
        scope: KeyScope::Window,
    },
    KeyEntry {
        keys: "ctrl-alt-u",
        action: PanelKey::Show(Tab::Resources),
        scope: KeyScope::Window,
    },
    KeyEntry {
        keys: "down",
        action: PanelKey::Next,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "up",
        action: PanelKey::Previous,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "right",
        action: PanelKey::Open,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "left",
        action: PanelKey::Collapse,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "enter",
        action: PanelKey::Expand,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "space",
        action: PanelKey::Expand,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "r",
        action: PanelKey::Restart,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "s",
        action: PanelKey::Stop,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "l",
        action: PanelKey::Release,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "i",
        action: PanelKey::PreviewImport,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "c",
        action: PanelKey::Connections,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "z",
        action: PanelKey::Sleep,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "delete",
        action: PanelKey::Kill,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "o",
        action: PanelKey::Sort,
        scope: KeyScope::Panel,
    },
    KeyEntry {
        keys: "escape",
        action: PanelKey::Close,
        scope: KeyScope::Panel,
    },
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn a_tab_key_opens_switches_and_closes() {
        let mut panel = SidePanel::new();
        assert_eq!(panel.shown(), None);
        assert_eq!(
            panel.press_tab(Tab::Resources),
            Change::Opened(Tab::Resources)
        );
        assert_eq!(
            panel.press_tab(Tab::Mcp),
            Change::Switched {
                from: Tab::Resources,
                to: Tab::Mcp
            }
        );
        assert_eq!(panel.press_tab(Tab::Mcp), Change::Closed(Tab::Mcp));
        assert_eq!(panel.shown(), None);
        // The toggle opens where it was last.
        assert_eq!(panel.toggle(), Change::Opened(Tab::Mcp));
        assert_eq!(panel.show(Tab::Mcp), Change::None);
        assert_eq!(panel.toggle(), Change::Closed(Tab::Mcp));
        assert_eq!(panel.close(), Change::None);
    }

    #[test]
    fn browser_command_opens_the_tab_and_toggle_reopens_it() {
        let id = "side_panel::ShowBrowserPanel";
        assert!(
            crate::commands::available(crate::commands::Situation::default())
                .any(|spec| spec.id() == id)
        );
        let mut panel = SidePanel::new();
        assert_eq!(panel.show(Tab::Browser), Change::Opened(Tab::Browser));
        assert_eq!(panel.show(Tab::Browser), Change::None);
        assert_eq!(panel.close(), Change::Closed(Tab::Browser));
        assert_eq!(panel.toggle(), Change::Opened(Tab::Browser));
        assert_eq!(
            panel.show(Tab::Mcp),
            Change::Switched {
                from: Tab::Browser,
                to: Tab::Mcp
            }
        );
    }

    #[test]
    fn the_keys_are_bound_once_and_leave_the_rest_of_the_window_alone() {
        let mut seen = HashSet::new();
        for entry in KEYS {
            assert!(seen.insert((entry.keys, entry.scope)), "{}", entry.keys);
        }
        let others: Vec<&str> = crate::composer::keys::KEYS
            .iter()
            .map(|entry| entry.keys)
            .chain(crate::switches::keys::KEYS.iter().map(|entry| entry.keys))
            .collect();
        for entry in KEYS.iter().filter(|e| e.scope == KeyScope::Window) {
            assert!(!others.contains(&entry.keys), "{}", entry.keys);
            // Bound by the session panel and the component library.
            for taken in [
                "ctrl-alt-a",
                "ctrl-alt-p",
                "ctrl-alt-r",
                "ctrl-alt-g",
                "ctrl-alt-h",
                "ctrl-alt-j",
            ] {
                assert_ne!(entry.keys, taken);
            }
        }
    }
}

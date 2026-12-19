//! Which session owns which tab.
//!
//! Tabs are created by the host (the browser helper or the extension), never by the agent,
//! and registered here. A session asking for another session's tab gets an error, not a
//! quiet switch. A sleeping session lets its tabs go; a closed session's tabs are handed
//! back to the host to close.

use std::collections::BTreeMap;

/// Which browser profile a tab lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// The agent's own profile.
    Agent,
    /// The owner's profile with the owner's sign-ins; reachable only when shared.
    Owner,
}

/// One registered tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabRecord {
    /// The session that holds the tab, if any.
    pub session: Option<String>,
    /// The profile it lives in.
    pub profile: Profile,
}

/// Why a session may not use a tab.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BindingError {
    /// No such tab.
    #[error("no tab {0}")]
    UnknownTab(String),
    /// Another session holds the tab.
    #[error("tab {0} belongs to another session")]
    NotOwner(String),
    /// The tab was let go (its session slept); claim it first.
    #[error("tab {0} is not held by this session")]
    Released(String),
    /// An owner tab that the owner has not shared with this session.
    #[error("tab {0} is the owner's and has not been shared")]
    NotShared(String),
    /// Unattended runs never get the owner's tabs.
    #[error("the owner's tabs are not available to unattended runs")]
    Autonomous,
    /// The id is already registered.
    #[error("tab {0} is already registered")]
    Duplicate(String),
}

/// The table "tab → session".
#[derive(Debug, Default)]
pub struct TabRegistry {
    tabs: BTreeMap<String, TabRecord>,
}

impl TabRegistry {
    /// An empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a tab the host created for `session` in the agent's profile.
    pub fn register(&mut self, tab: &str, session: &str) -> Result<(), BindingError> {
        self.insert(tab, Some(session.to_owned()), Profile::Agent)
    }

    /// Registers one of the owner's tabs; no session holds it until the owner shares it.
    pub fn register_owner_tab(&mut self, tab: &str) -> Result<(), BindingError> {
        self.insert(tab, None, Profile::Owner)
    }

    fn insert(
        &mut self,
        tab: &str,
        session: Option<String>,
        profile: Profile,
    ) -> Result<(), BindingError> {
        if self.tabs.contains_key(tab) {
            return Err(BindingError::Duplicate(tab.to_owned()));
        }
        self.tabs
            .insert(tab.to_owned(), TabRecord { session, profile });
        Ok(())
    }

    /// Checks that `session` may act on `tab`.
    pub fn check(&self, tab: &str, session: &str, autonomous: bool) -> Result<(), BindingError> {
        let r = self
            .tabs
            .get(tab)
            .ok_or_else(|| BindingError::UnknownTab(tab.to_owned()))?;
        if r.profile == Profile::Owner && autonomous {
            return Err(BindingError::Autonomous);
        }
        match (&r.session, r.profile) {
            (Some(s), _) if s == session => Ok(()),
            (Some(_), _) => Err(BindingError::NotOwner(tab.to_owned())),
            (None, Profile::Owner) => Err(BindingError::NotShared(tab.to_owned())),
            (None, Profile::Agent) => Err(BindingError::Released(tab.to_owned())),
        }
    }

    /// Takes a released agent tab for `session`.
    pub fn claim(&mut self, tab: &str, session: &str) -> Result<(), BindingError> {
        let r = self
            .tabs
            .get_mut(tab)
            .ok_or_else(|| BindingError::UnknownTab(tab.to_owned()))?;
        match (&r.session, r.profile) {
            (_, Profile::Owner) => Err(BindingError::NotShared(tab.to_owned())),
            (Some(s), _) if s != session => Err(BindingError::NotOwner(tab.to_owned())),
            _ => {
                r.session = Some(session.to_owned());
                Ok(())
            }
        }
    }

    /// The owner shares one of their tabs with `session` (a button in the window).
    pub fn share_owner_tab(
        &mut self,
        tab: &str,
        session: &str,
        autonomous: bool,
    ) -> Result<(), BindingError> {
        if autonomous {
            return Err(BindingError::Autonomous);
        }
        let r = self
            .tabs
            .get_mut(tab)
            .ok_or_else(|| BindingError::UnknownTab(tab.to_owned()))?;
        if r.profile != Profile::Owner {
            return Err(BindingError::NotShared(tab.to_owned()));
        }
        r.session = Some(session.to_owned());
        Ok(())
    }

    /// The owner takes a shared tab back; access ends at once.
    pub fn revoke(&mut self, tab: &str) {
        if let Some(r) = self
            .tabs
            .get_mut(tab)
            .filter(|r| r.profile == Profile::Owner)
        {
            r.session = None;
        }
    }

    /// The session went to sleep: its agent tabs are let go, shared owner tabs revoked.
    /// Returns the tabs that were let go.
    pub fn release_session(&mut self, session: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (id, r) in &mut self.tabs {
            if r.session.as_deref() == Some(session) {
                r.session = None;
                out.push(id.clone());
            }
        }
        out
    }

    /// The session was closed or deleted: its agent tabs leave the table and are returned
    /// for the host to close; shared owner tabs are revoked and stay open.
    pub fn close_session(&mut self, session: &str) -> Vec<String> {
        let mut closed = Vec::new();
        self.tabs.retain(|id, r| {
            if r.session.as_deref() != Some(session) {
                return true;
            }
            if r.profile == Profile::Owner {
                r.session = None;
                return true;
            }
            closed.push(id.clone());
            false
        });
        closed
    }

    /// The host reports a tab closed by the user or the page.
    pub fn forget(&mut self, tab: &str) {
        self.tabs.remove(tab);
    }

    /// Tabs `session` holds, in id order.
    pub fn tabs_of(&self, session: &str) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|(_, r)| r.session.as_deref() == Some(session))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The record of one tab.
    pub fn get(&self, tab: &str) -> Option<&TabRecord> {
        self.tabs.get(tab)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_session_is_refused() {
        let mut t = TabRegistry::new();
        assert_eq!(t.register("1", "a"), Ok(()));
        assert_eq!(t.check("1", "a", false), Ok(()));
        assert_eq!(
            t.check("1", "b", false),
            Err(BindingError::NotOwner("1".into()))
        );
        assert_eq!(t.claim("1", "b"), Err(BindingError::NotOwner("1".into())));
        assert_eq!(
            t.register("1", "b"),
            Err(BindingError::Duplicate("1".into()))
        );
        assert_eq!(
            t.check("9", "a", false),
            Err(BindingError::UnknownTab("9".into()))
        );
    }

    #[test]
    fn sleep_releases_and_close_returns_tabs() {
        let mut t = TabRegistry::new();
        let _ = t.register("1", "a");
        let _ = t.register("2", "a");
        let _ = t.register("3", "b");
        assert_eq!(t.release_session("a"), vec!["1".to_owned(), "2".to_owned()]);
        assert_eq!(
            t.check("1", "a", false),
            Err(BindingError::Released("1".into()))
        );
        assert_eq!(t.claim("1", "b"), Ok(()));
        assert_eq!(t.tabs_of("b"), vec!["1".to_owned(), "3".to_owned()]);
        assert_eq!(t.close_session("b"), vec!["1".to_owned(), "3".to_owned()]);
        assert!(t.get("1").is_none());
        assert!(t.get("2").is_some());
    }

    #[test]
    fn owner_tabs_need_sharing_and_never_go_to_unattended_runs() {
        let mut t = TabRegistry::new();
        let _ = t.register_owner_tab("o");
        assert_eq!(
            t.check("o", "a", false),
            Err(BindingError::NotShared("o".into()))
        );
        assert_eq!(t.claim("o", "a"), Err(BindingError::NotShared("o".into())));
        assert_eq!(
            t.share_owner_tab("o", "a", true),
            Err(BindingError::Autonomous)
        );
        assert_eq!(t.share_owner_tab("o", "a", false), Ok(()));
        assert_eq!(t.check("o", "a", false), Ok(()));
        assert_eq!(t.check("o", "a", true), Err(BindingError::Autonomous));
        t.revoke("o");
        assert_eq!(
            t.check("o", "a", false),
            Err(BindingError::NotShared("o".into()))
        );
        let _ = t.share_owner_tab("o", "a", false);
        assert!(
            t.close_session("a").is_empty(),
            "owner tabs are not closed with the session"
        );
        assert_eq!(
            t.check("o", "a", false),
            Err(BindingError::NotShared("o".into()))
        );
    }
}

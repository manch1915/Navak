//! The count of sessions waiting for the owner on the window's taskbar
//! button (`navak_win::taskbar`), cleared at zero. Not used off screen: a
//! check window has no taskbar button.

use gpui_kit::{App, Entity};

use crate::i18n::Strings;
use crate::sidebar::Sidebar;

/// What the badge shows for `waiting` sessions, and whether it changed
/// from `shown`.
pub fn next_badge(shown: Option<u32>, waiting: usize) -> Option<u32> {
    let count = u32::try_from(waiting).unwrap_or(u32::MAX);
    (shown != Some(count)).then_some(count)
}

/// Follows `sidebar` and keeps the badge of the window `hwnd` up to date.
pub fn follow(sidebar: &Entity<Sidebar>, hwnd: isize, strings: &'static Strings, cx: &mut App) {
    let mut shown: Option<u32> = None;
    cx.observe(sidebar, move |sidebar, cx| {
        let waiting = sidebar.read(cx).waiting_count();
        let Some(count) = next_badge(shown, waiting) else {
            return;
        };
        let text = strings.panels.edit.badge.replace("{n}", &count.to_string());
        match navak_win::taskbar::set_badge(hwnd, count, &text) {
            Ok(()) => shown = Some(count),
            // No taskbar button yet (the shell is starting): tried again
            // with the next change.
            Err(error) => tracing::debug!(%error, "taskbar badge not set"),
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_badge_should_change_only_when_the_count_does() {
        assert_eq!(next_badge(None, 0), Some(0));
        assert_eq!(next_badge(Some(0), 2), Some(2));
        assert_eq!(next_badge(Some(2), 2), None);
        assert_eq!(next_badge(Some(2), 0), Some(0));
    }
}

//! The check every action passes before it touches the desktop.
//!
//! Order matters: the window must exist, must not run with higher rights than the service (Windows would
//! drop the input silently), its application must hold a grant at the needed level, and a point action
//! must land on a window of that same process, so a click cannot fall through to whatever is underneath.

use std::time::Instant;

use crate::error::DesktopError;
use crate::permissions::{AccessLevel, AppId, GrantReader};

pub use navak_core::desktop::DesktopAction;

/// Windows mandatory integrity levels, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IntegrityLevel {
    /// Untrusted.
    Untrusted,
    /// Low (sandboxed browser tabs).
    Low,
    /// Medium (ordinary user processes).
    Medium,
    /// Medium plus (UIAccess processes).
    MediumPlus,
    /// High (elevated, "Run as administrator").
    High,
    /// System.
    System,
}

impl IntegrityLevel {
    /// Level from the RID of the token's integrity SID (`SECURITY_MANDATORY_*_RID`).
    pub fn from_rid(rid: u32) -> Self {
        match rid {
            0..0x1000 => Self::Untrusted,
            0x1000..0x2000 => Self::Low,
            0x2000..0x2100 => Self::Medium,
            0x2100..0x3000 => Self::MediumPlus,
            0x3000..0x4000 => Self::High,
            _ => Self::System,
        }
    }
}

/// What the service knows about a top-level window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowFacts {
    /// Native handle.
    pub hwnd: isize,
    /// Owning process.
    pub pid: u32,
    /// Executable and signer of the owning process.
    pub app: AppId,
    /// Integrity level of the owning process.
    pub integrity: IntegrityLevel,
}

/// Port to the window system; the real implementation wraps `WindowFromPoint`, `GetAncestor`,
/// `GetWindowThreadProcessId` and the process token.
pub trait WindowInspector {
    /// Facts about a top-level window.
    fn window(&self, hwnd: isize) -> Result<WindowFacts, DesktopError>;
    /// The top-level window under a physical point, if any.
    fn window_at(&self, x: i32, y: i32) -> Option<WindowFacts>;
    /// Integrity level of the service process itself.
    fn own_integrity(&self) -> IntegrityLevel;
}

/// One action about to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionRequest {
    /// What to do.
    pub action: DesktopAction,
    /// Window the agent aimed at (from the snapshot or screenshot).
    pub target_hwnd: isize,
    /// Physical point for point actions (start point for drag).
    pub point: Option<(i32, i32)>,
}

/// Approves or refuses an action; on approval returns the level the application holds.
pub fn check_action(
    request: &ActionRequest,
    inspector: &dyn WindowInspector,
    grants: &GrantReader,
    now: Instant,
) -> Result<AccessLevel, DesktopError> {
    let target = inspector.window(request.target_hwnd)?;
    let own = inspector.own_integrity();
    if target.integrity > own {
        return Err(DesktopError::HigherIntegrity);
    }
    let needed = request.action.required_level();
    let granted = grants.check(&target.app, needed, now)?;
    if request.action.targets_point() {
        let (x, y) = request
            .point
            .ok_or_else(|| DesktopError::InvalidArgument("point action without a point".into()))?;
        let under = inspector
            .window_at(x, y)
            .ok_or(DesktopError::PointOutsideTarget)?;
        // Same process and same executable: a dialog of the app is fine, anything else is a click-through.
        if under.pid != target.pid || under.app != target.app {
            return Err(DesktopError::PointOutsideTarget);
        }
        if under.integrity > own {
            return Err(DesktopError::HigherIntegrity);
        }
    }
    Ok(granted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{Categorizer, DEFAULT_IDLE_LIMIT, grant_table};
    use crate::tree::Rect;

    struct FakeWindows {
        own: IntegrityLevel,
        windows: Vec<(WindowFacts, Rect)>,
    }

    impl WindowInspector for FakeWindows {
        fn window(&self, hwnd: isize) -> Result<WindowFacts, DesktopError> {
            self.windows
                .iter()
                .find(|(w, _)| w.hwnd == hwnd)
                .map(|(w, _)| w.clone())
                .ok_or(DesktopError::WindowUnavailable)
        }
        fn window_at(&self, x: i32, y: i32) -> Option<WindowFacts> {
            // First in the list is topmost.
            self.windows
                .iter()
                .find(|(_, r)| r.contains(x, y))
                .map(|(w, _)| w.clone())
        }
        fn own_integrity(&self) -> IntegrityLevel {
            self.own
        }
    }

    fn facts(hwnd: isize, pid: u32, exe: &str, integrity: IntegrityLevel) -> WindowFacts {
        WindowFacts {
            hwnd,
            pid,
            app: AppId::new(exe, None),
            integrity,
        }
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    fn desktop() -> FakeWindows {
        FakeWindows {
            own: IntegrityLevel::Medium,
            windows: vec![
                // A save dialog of Notepad on top of Notepad.
                (
                    facts(3, 100, r"C:\Windows\notepad.exe", IntegrityLevel::Medium),
                    rect(150, 150, 200, 100),
                ),
                // Telegram is above Notepad and overlaps its right edge.
                (
                    facts(2, 200, r"C:\Apps\Telegram.exe", IntegrityLevel::Medium),
                    rect(700, 0, 600, 900),
                ),
                (
                    facts(1, 100, r"C:\Windows\notepad.exe", IntegrityLevel::Medium),
                    rect(100, 100, 800, 600),
                ),
                (
                    facts(9, 300, r"C:\Windows\regedit.exe", IntegrityLevel::High),
                    rect(-1920, 0, 800, 600),
                ),
            ],
        }
    }

    fn req(action: DesktopAction, hwnd: isize, point: Option<(i32, i32)>) -> ActionRequest {
        ActionRequest {
            action,
            target_hwnd: hwnd,
            point,
        }
    }

    #[test]
    fn config_deny_removes_old_grants_and_preserves_category_ceilings() {
        use navak_core::config::Config;
        let settings = Config::parse(
            r#"[desktop]
forbidden_apps = ['C:/Apps/Telegram.exe', '\\files\share\private.exe']
"#,
        )
        .unwrap()
        .config
        .desktop;
        let now = Instant::now();
        let (mut owner, reader) = grant_table(&settings, DEFAULT_IDLE_LIMIT);
        let telegram = AppId::new(r"C:\Apps\Telegram.exe", None);
        let same_name = AppId::new(r"C:\Elsewhere\Telegram.exe", None);
        assert!(matches!(
            owner.grant(&telegram, AccessLevel::View, now),
            Err(DesktopError::Forbidden(_))
        ));
        assert_eq!(
            reader.categorize(&AppId::new(r"\\?\C:\Apps\Telegram.exe", None)),
            crate::permissions::Category::Forbidden
        );
        assert_eq!(
            reader.categorize(&AppId::new(r"\\?\UNC\files\share\PRIVATE.exe", None)),
            crate::permissions::Category::Forbidden
        );
        owner.grant(&same_name, AccessLevel::Full, now).unwrap();
        let clear = Config::default().desktop;
        owner.set_categorizer(&clear);
        owner.grant(&telegram, AccessLevel::Full, now).unwrap();
        owner.set_categorizer(&settings);
        // No access attempt during the ban. Its removal must not restore the old grant.
        owner.set_categorizer(&clear);
        assert!(matches!(
            check_action(
                &req(DesktopAction::SetValue, 2, None),
                &desktop(),
                &reader,
                now
            ),
            Err(DesktopError::NotGranted(_))
        ));
        assert_eq!(reader.level(&same_name, now), Some(AccessLevel::Full));
        owner.grant(&telegram, AccessLevel::View, now).unwrap();
        assert_eq!(
            check_action(
                &req(DesktopAction::Snapshot, 2, None),
                &desktop(),
                &reader,
                now
            ),
            Ok(AccessLevel::View)
        );

        for (exe, action) in [
            (r"C:\Fixture\chrome.exe", DesktopAction::SetValue),
            (r"C:\Fixture\pwsh.exe", DesktopAction::Type),
            (r"C:\Fixture\electrum.exe", DesktopAction::Invoke),
        ] {
            let window = facts(15, 42, exe, IntegrityLevel::Medium);
            owner.grant(&window.app, AccessLevel::Full, now).unwrap();
            let windows = FakeWindows {
                own: IntegrityLevel::Medium,
                windows: vec![(window, rect(0, 0, 20, 20))],
            };
            assert!(matches!(
                check_action(&req(action, 15, None), &windows, &reader, now),
                Err(DesktopError::CategoryCeiling { .. })
            ));
        }
    }

    #[test]
    fn action_levels() {
        assert_eq!(DesktopAction::Snapshot.required_level(), AccessLevel::View);
        assert_eq!(DesktopAction::Invoke.required_level(), AccessLevel::Click);
        assert_eq!(
            DesktopAction::LeftClick.required_level(),
            AccessLevel::Click
        );
        assert_eq!(DesktopAction::SetValue.required_level(), AccessLevel::Full);
        assert_eq!(
            DesktopAction::RightClick.required_level(),
            AccessLevel::Full
        );
        assert_eq!(DesktopAction::Type.required_level(), AccessLevel::Full);
    }

    #[test]
    fn integrity_from_rid() {
        assert_eq!(IntegrityLevel::from_rid(0x0000), IntegrityLevel::Untrusted);
        assert_eq!(IntegrityLevel::from_rid(0x1000), IntegrityLevel::Low);
        assert_eq!(IntegrityLevel::from_rid(0x2000), IntegrityLevel::Medium);
        assert_eq!(IntegrityLevel::from_rid(0x2100), IntegrityLevel::MediumPlus);
        assert_eq!(IntegrityLevel::from_rid(0x3000), IntegrityLevel::High);
        assert_eq!(IntegrityLevel::from_rid(0x4000), IntegrityLevel::System);
    }

    #[test]
    fn click_inside_the_granted_window_and_its_dialog_passes() {
        let (mut authority, reader) = grant_table(Categorizer::default(), DEFAULT_IDLE_LIMIT);
        let now = Instant::now();
        authority
            .grant(
                &AppId::new(r"C:\Windows\notepad.exe", None),
                AccessLevel::Click,
                now,
            )
            .unwrap();
        let w = desktop();
        assert_eq!(
            check_action(
                &req(DesktopAction::LeftClick, 1, Some((200, 400))),
                &w,
                &reader,
                now
            ),
            Ok(AccessLevel::Click)
        );
        assert!(
            check_action(
                &req(DesktopAction::LeftClick, 1, Some((160, 160))),
                &w,
                &reader,
                now
            )
            .is_ok()
        );
        assert!(check_action(&req(DesktopAction::Invoke, 1, None), &w, &reader, now).is_ok());
    }

    #[test]
    fn click_through_to_another_app_is_refused() {
        let (mut authority, reader) = grant_table(Categorizer::default(), DEFAULT_IDLE_LIMIT);
        let now = Instant::now();
        authority
            .grant(
                &AppId::new(r"C:\Windows\notepad.exe", None),
                AccessLevel::Full,
                now,
            )
            .unwrap();
        let w = desktop();
        // Inside Notepad's rectangle but Telegram is on top there.
        assert_eq!(
            check_action(
                &req(DesktopAction::LeftClick, 1, Some((750, 300))),
                &w,
                &reader,
                now
            ),
            Err(DesktopError::PointOutsideTarget)
        );
        // Bare desktop under the point.
        assert_eq!(
            check_action(
                &req(DesktopAction::LeftClick, 1, Some((5000, 5000))),
                &w,
                &reader,
                now
            ),
            Err(DesktopError::PointOutsideTarget)
        );
        assert!(matches!(
            check_action(&req(DesktopAction::LeftClick, 1, None), &w, &reader, now),
            Err(DesktopError::InvalidArgument(_))
        ));
    }

    #[test]
    fn higher_integrity_window_is_refused_even_with_a_grant() {
        let (mut authority, reader) = grant_table(Categorizer::default(), DEFAULT_IDLE_LIMIT);
        let now = Instant::now();
        authority
            .grant(
                &AppId::new(r"C:\Windows\regedit.exe", None),
                AccessLevel::Full,
                now,
            )
            .unwrap();
        let w = desktop();
        assert_eq!(
            check_action(&req(DesktopAction::Snapshot, 9, None), &w, &reader, now),
            Err(DesktopError::HigherIntegrity)
        );
        let mut elevated_service = desktop();
        elevated_service.own = IntegrityLevel::High;
        assert!(
            check_action(
                &req(DesktopAction::Snapshot, 9, None),
                &elevated_service,
                &reader,
                now
            )
            .is_ok()
        );
    }

    #[test]
    fn missing_grant_or_low_level_is_refused() {
        let (mut authority, reader) = grant_table(Categorizer::default(), DEFAULT_IDLE_LIMIT);
        let now = Instant::now();
        let w = desktop();
        assert!(matches!(
            check_action(&req(DesktopAction::Snapshot, 1, None), &w, &reader, now),
            Err(DesktopError::NotGranted(_))
        ));
        authority
            .grant(
                &AppId::new(r"C:\Windows\notepad.exe", None),
                AccessLevel::View,
                now,
            )
            .unwrap();
        assert!(check_action(&req(DesktopAction::Snapshot, 1, None), &w, &reader, now).is_ok());
        assert!(matches!(
            check_action(&req(DesktopAction::SetValue, 1, None), &w, &reader, now),
            Err(DesktopError::LevelTooLow { .. })
        ));
        assert_eq!(
            check_action(&req(DesktopAction::Snapshot, 77, None), &w, &reader, now),
            Err(DesktopError::WindowUnavailable)
        );
    }
}

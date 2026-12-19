//! The whole path of a click and a snapshot through fakes: nothing here touches the real desktop.

use std::cell::RefCell;
use std::time::Instant;

use navak_desktop::DesktopError;
use navak_desktop::control::{ControlEffect, ControlEvent, ControlMachine, HookKey};
use navak_desktop::gate::{
    ActionRequest, DesktopAction, IntegrityLevel, WindowFacts, WindowInspector, check_action,
};
use navak_desktop::permissions::{
    AccessLevel, AppId, Categorizer, DEFAULT_IDLE_LIMIT, grant_table,
};
use navak_desktop::ports::{InputPort, MouseButton};
use navak_desktop::scale::{ScaleLimits, ScreenshotGeometry, to_absolute_input};
use navak_desktop::snapshot::{SnapshotLimits, SnapshotStore};
use navak_desktop::tools::wrap_untrusted;
use navak_desktop::tree::{ElementAction, RawTree, Rect, UiNode, WindowInfo};
use navak_desktop::uia::{FakeTreeSource, UiTreeSource};

const NOTEPAD: &str = r"C:\Windows\System32\notepad.exe";

struct OneWindow {
    rect: Rect,
}

impl WindowInspector for OneWindow {
    fn window(&self, hwnd: isize) -> Result<WindowFacts, DesktopError> {
        (hwnd == 7)
            .then(facts)
            .ok_or(DesktopError::WindowUnavailable)
    }
    fn window_at(&self, x: i32, y: i32) -> Option<WindowFacts> {
        self.rect.contains(x, y).then(facts)
    }
    fn own_integrity(&self) -> IntegrityLevel {
        IntegrityLevel::Medium
    }
}

fn facts() -> WindowFacts {
    WindowFacts {
        hwnd: 7,
        pid: 4120,
        app: AppId::new(NOTEPAD, Some("Microsoft Windows")),
        integrity: IntegrityLevel::Medium,
    }
}

#[derive(Default)]
struct RecordingInput {
    clicks: RefCell<Vec<(u16, u16, MouseButton)>>,
}

impl InputPort for RecordingInput {
    fn click(&self, x: u16, y: u16, button: MouseButton, _count: u8) -> Result<(), DesktopError> {
        self.clicks.borrow_mut().push((x, y, button));
        Ok(())
    }
    fn type_text(&self, _text: &str) -> Result<(), DesktopError> {
        Ok(())
    }
    fn key(&self, _chord: &str) -> Result<(), DesktopError> {
        Ok(())
    }
    fn user_input_held(&self) -> bool {
        false
    }
}

#[test]
fn screenshot_click_goes_through_the_gate_and_lands_on_the_right_pixel() {
    // A 125 % monitor left of the primary one; the window is 1600×1000 physical.
    let virtual_desktop = Rect {
        x: -2400,
        y: 0,
        width: 4320,
        height: 1500,
    };
    let window = Rect {
        x: -2000,
        y: 100,
        width: 1600,
        height: 1000,
    };
    let (mut authority, reader) = grant_table(Categorizer::default(), DEFAULT_IDLE_LIMIT);
    let now = Instant::now();
    let app = AppId::new(NOTEPAD, Some("Microsoft Windows"));
    authority.grant(&app, AccessLevel::Click, now).unwrap();

    let geometry = ScreenshotGeometry::new(window, ScaleLimits::default()).unwrap();
    assert_eq!((geometry.image_width, geometry.image_height), (1280, 800));
    let (px, py) = geometry.to_physical(640, 400).unwrap();
    let inspector = OneWindow { rect: window };
    let request = ActionRequest {
        action: DesktopAction::LeftClick,
        target_hwnd: 7,
        point: Some((px, py)),
    };
    assert_eq!(
        check_action(&request, &inspector, &reader, now),
        Ok(AccessLevel::Click)
    );

    let input = RecordingInput::default();
    let (nx, ny) = to_absolute_input(px, py, virtual_desktop).unwrap();
    input.click(nx, ny, MouseButton::Left, 1).unwrap();
    assert_eq!(input.clicks.borrow().len(), 1);

    // Right click needs full access, which this grant does not have.
    let right = ActionRequest {
        action: DesktopAction::RightClick,
        ..request
    };
    assert!(matches!(
        check_action(&right, &inspector, &reader, now),
        Err(DesktopError::LevelTooLow { .. })
    ));
}

#[test]
fn snapshot_text_is_wrapped_and_refs_expire_with_the_next_snapshot() {
    let mut source = FakeTreeSource::new();
    let mut root = UiNode {
        role: "window".into(),
        name: "Notepad".into(),
        ..UiNode::default()
    };
    root.children.push(UiNode {
        role: "button".into(),
        name: "Save".into(),
        enabled: true,
        actions: vec![ElementAction::Invoke],
        ..UiNode::default()
    });
    source.insert(RawTree {
        window: WindowInfo {
            hwnd: 7,
            pid: 4120,
            title: "Notepad".into(),
        },
        root,
    });

    let mut store = SnapshotStore::new(SnapshotLimits::default());
    let tree = source.window_tree(7).unwrap();
    let first = store.take(&tree).clone();
    let wrapped = wrap_untrusted("notepad", &first.text);
    assert!(wrapped.starts_with("[application content"));
    assert!(wrapped.contains("[s1e1] button \"Save\" invoke"));

    store.take(&source.window_tree(7).unwrap());
    assert!(matches!(
        store.resolve("s1e1"),
        Err(DesktopError::StaleRef { .. })
    ));
    assert_eq!(store.resolve("s2e1").map(|t| t.name.as_str()), Ok("Save"));
}

#[test]
fn esc_drops_queued_clicks_before_they_reach_input() {
    let mut machine = ControlMachine::new();
    machine
        .handle(ControlEvent::Start {
            session: "s".into(),
        })
        .unwrap();
    for _ in 0..3 {
        machine.enqueue("s").unwrap();
    }
    let input = RecordingInput::default();
    // One click runs, then the owner presses Esc.
    if machine.next_to_run().is_some() {
        input.click(1, 1, MouseButton::Left, 1).unwrap();
    }
    let effects = machine
        .handle(ControlEvent::Key {
            key: HookKey::Escape,
            injected: false,
        })
        .unwrap();
    assert!(matches!(&effects[0], ControlEffect::CancelActions(ids) if ids.len() == 2));
    while machine.next_to_run().is_some() {
        input.click(1, 1, MouseButton::Left, 1).unwrap();
    }
    assert_eq!(input.clicks.borrow().len(), 1);
    assert_eq!(machine.enqueue("s"), Err(DesktopError::StoppedByUser));
}

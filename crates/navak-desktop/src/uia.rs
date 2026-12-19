//! Reading a window's UI tree behind a port, so the rest of the crate is tested without touching the desktop.
//!
//! The real reader only reads: it builds one cached subtree request and copies the cached values out.
//! It never calls a pattern method, moves focus or sends input.

use std::cell::Cell;
use std::collections::HashMap;

use crate::error::DesktopError;
use crate::tree::RawTree;

/// Maximum node budget for copying a window into Rust. UI Automation builds the native cache first.
pub const MAX_TREE_NODES: usize = 5_000;
/// Deepest level copied out of one window.
pub const MAX_TREE_DEPTH: usize = 64;

/// Source of UI trees for top-level windows.
pub trait UiTreeSource {
    /// Reads the tree of the window with the given native handle.
    fn window_tree(&self, hwnd: isize) -> Result<RawTree, DesktopError>;
}

/// In-memory source for tests: returns prepared trees and counts calls.
#[derive(Debug, Default)]
pub struct FakeTreeSource {
    trees: HashMap<isize, RawTree>,
    calls: Cell<usize>,
}

impl FakeTreeSource {
    /// Empty source; every window is unavailable until added.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds or replaces the tree for its window handle.
    pub fn insert(&mut self, tree: RawTree) {
        self.trees.insert(tree.window.hwnd, tree);
    }

    /// Number of `window_tree` calls so far.
    pub fn calls(&self) -> usize {
        self.calls.get()
    }
}

impl UiTreeSource for FakeTreeSource {
    fn window_tree(&self, hwnd: isize) -> Result<RawTree, DesktopError> {
        self.calls.set(self.calls.get() + 1);
        self.trees
            .get(&hwnd)
            .cloned()
            .ok_or(DesktopError::WindowUnavailable)
    }
}

#[cfg(windows)]
pub use real::UiaTreeSource;

#[cfg(windows)]
mod real {
    use uiautomation::types::{ControlType, ElementMode, Handle, TreeScope, UIProperty};
    use uiautomation::variants::Variant;
    use uiautomation::{UIAutomation, UIElement};

    use super::{MAX_TREE_DEPTH, MAX_TREE_NODES, UiTreeSource};
    use crate::error::DesktopError;
    use crate::tree::{ElementAction, RawTree, Rect, UiNode, WindowInfo};

    /// Properties fetched in the single cached request; everything the snapshot shows comes from here.
    const PROPERTIES: [UIProperty; 15] = [
        UIProperty::Name,
        UIProperty::ControlType,
        UIProperty::AutomationId,
        UIProperty::BoundingRectangle,
        UIProperty::IsEnabled,
        UIProperty::IsOffscreen,
        UIProperty::IsPassword,
        UIProperty::ProcessId,
        UIProperty::RuntimeId,
        UIProperty::ValueValue,
        UIProperty::IsInvokePatternAvailable,
        UIProperty::IsValuePatternAvailable,
        UIProperty::IsTogglePatternAvailable,
        UIProperty::IsSelectionItemPatternAvailable,
        UIProperty::IsExpandCollapsePatternAvailable,
    ];

    /// Reads trees through Windows UI Automation (COM, multithreaded apartment on the calling thread).
    pub struct UiaTreeSource {
        automation: UIAutomation,
    }

    impl std::fmt::Debug for UiaTreeSource {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("UiaTreeSource")
        }
    }

    fn automation_error(error: uiautomation::Error) -> DesktopError {
        DesktopError::Automation(error.to_string())
    }

    impl UiaTreeSource {
        /// Creates the automation client; initialises COM on this thread.
        pub fn new() -> Result<Self, DesktopError> {
            Ok(Self {
                automation: UIAutomation::new().map_err(automation_error)?,
            })
        }

        /// Reads one window only if its root belongs to the expected process.
        pub fn window_tree_for_process(
            &self,
            hwnd: isize,
            expected_pid: u32,
        ) -> Result<RawTree, DesktopError> {
            self.read_window(hwnd, Some(expected_pid))
        }

        fn read_window(
            &self,
            hwnd: isize,
            expected_pid: Option<u32>,
        ) -> Result<RawTree, DesktopError> {
            // A null handle is "no window"; refusing here keeps it from ever meaning the desktop root.
            if hwnd == 0 {
                return Err(DesktopError::WindowUnavailable);
            }
            let window = self
                .automation
                .element_from_handle(Handle::from(hwnd))
                .map_err(|_| DesktopError::WindowUnavailable)?;
            let pid = window
                .get_process_id()
                .map_err(|_| DesktopError::WindowUnavailable)?;
            if pid == 0 || expected_pid.is_some_and(|expected| expected != pid) {
                return Err(DesktopError::WindowUnavailable);
            }
            let cache = self
                .automation
                .create_cache_request()
                .map_err(automation_error)?;
            for property in PROPERTIES {
                cache.add_property(property).map_err(automation_error)?;
            }
            cache
                .add_property(UIProperty::IsScrollPatternAvailable)
                .map_err(automation_error)?;
            cache
                .set_tree_scope(TreeScope::Subtree)
                .map_err(automation_error)?;
            let control_view = self
                .automation
                .get_control_view_condition()
                .map_err(automation_error)?;
            let process = self
                .automation
                .create_property_condition(
                    UIProperty::ProcessId,
                    Variant::from(pid.cast_signed()),
                    None,
                )
                .map_err(automation_error)?;
            let owned_controls = self
                .automation
                .create_and_condition(control_view, process)
                .map_err(automation_error)?;
            cache
                .set_tree_filter(owned_controls)
                .map_err(automation_error)?;
            // Cache-only elements: cheaper, and they cannot be used to act, which suits a read path.
            cache
                .set_element_mode(ElementMode::None)
                .map_err(automation_error)?;
            let root = window
                .build_updated_cache(&cache)
                .map_err(|_| DesktopError::WindowUnavailable)?;
            if root.get_cached_process_id().ok().map(i32::cast_unsigned) != Some(pid) {
                return Err(DesktopError::WindowUnavailable);
            }
            let mut budget = MAX_TREE_NODES;
            let root_node = copy_node(&root, pid, 0, &mut budget);
            Ok(RawTree {
                window: WindowInfo {
                    hwnd,
                    pid,
                    title: root_node.name.clone(),
                },
                root: root_node,
            })
        }
    }

    impl UiTreeSource for UiaTreeSource {
        fn window_tree(&self, hwnd: isize) -> Result<RawTree, DesktopError> {
            self.read_window(hwnd, None)
        }
    }

    fn flag(element: &UIElement, property: UIProperty) -> bool {
        element
            .get_cached_property_value(property)
            .ok()
            .and_then(|v: Variant| v.try_into().ok())
            .unwrap_or(false)
    }

    /// Lower-case control type name, e.g. `MenuItem` becomes `menuitem`.
    pub(crate) fn role_name(control: ControlType) -> String {
        format!("{control:?}").to_lowercase()
    }

    fn field_value(
        password: Option<bool>,
        editable: bool,
        read: impl FnOnce() -> Option<String>,
    ) -> (bool, Option<String>) {
        let protected = password.unwrap_or(editable);
        let value = if editable && !protected { read() } else { None };
        (protected, value)
    }

    fn eligible_children<T>(
        protected: bool,
        depth: usize,
        remaining: usize,
        fetch: impl FnOnce() -> Vec<T>,
    ) -> Vec<T> {
        if protected || depth >= MAX_TREE_DEPTH || remaining == 0 {
            Vec::new()
        } else {
            fetch()
        }
    }

    fn copy_node(element: &UIElement, pid: u32, depth: usize, budget: &mut usize) -> UiNode {
        *budget = budget.saturating_sub(1);
        let mut actions = Vec::new();
        for (property, action) in [
            (UIProperty::IsInvokePatternAvailable, ElementAction::Invoke),
            (UIProperty::IsValuePatternAvailable, ElementAction::SetValue),
            (UIProperty::IsTogglePatternAvailable, ElementAction::Toggle),
            (
                UIProperty::IsSelectionItemPatternAvailable,
                ElementAction::Select,
            ),
            (
                UIProperty::IsExpandCollapsePatternAvailable,
                ElementAction::Expand,
            ),
            (UIProperty::IsScrollPatternAvailable, ElementAction::Scroll),
        ] {
            if flag(element, property) {
                actions.push(action);
            }
        }
        actions.sort();
        let (password, value) = field_value(
            element.is_cached_password().ok(),
            actions.contains(&ElementAction::SetValue),
            || {
                element
                    .get_cached_property_value(UIProperty::ValueValue)
                    .ok()
                    .and_then(|v| v.get_string().ok())
            },
        );
        let rect = element
            .get_cached_bounding_rectangle()
            .map(|r| Rect::from_edges(r.get_left(), r.get_top(), r.get_right(), r.get_bottom()))
            .unwrap_or_default();
        let mut node = UiNode {
            role: element
                .get_cached_control_type()
                .map(role_name)
                .unwrap_or_else(|_| "unknown".into()),
            name: if depth == 0 && password {
                String::new()
            } else {
                element.get_cached_name().unwrap_or_default()
            },
            automation_id: element.get_cached_automation_id().unwrap_or_default(),
            value,
            rect,
            enabled: element.is_cached_enabled().unwrap_or(false),
            offscreen: element.is_cached_offscreen().unwrap_or(false),
            password,
            actions,
            runtime_id: element.get_runtime_id().unwrap_or_default(),
            children: Vec::new(),
        };
        for child in eligible_children(node.password, depth, *budget, || {
            element.get_cached_children().unwrap_or_default()
        }) {
            if *budget == 0 {
                break;
            }
            if child.get_cached_process_id().ok().map(i32::cast_unsigned) == Some(pid) {
                node.children
                    .push(copy_node(&child, pid, depth + 1, budget));
            } else {
                *budget -= 1;
            }
        }
        node
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn exhausted_node_budget_skips_the_native_child_array() {
            let calls = std::cell::Cell::new(0);
            let fetch = || {
                calls.set(calls.get() + 1);
                vec![1]
            };
            assert!(eligible_children(false, 0, 0, fetch).is_empty());
            assert!(eligible_children(true, 0, 1, fetch).is_empty());
            assert!(eligible_children(false, MAX_TREE_DEPTH, 1, fetch).is_empty());
            assert_eq!(calls.get(), 0);
            assert_eq!(eligible_children(false, 0, 1, fetch), [1]);
            assert_eq!(calls.get(), 1);
        }

        #[test]
        fn only_an_explicitly_unprotected_editable_field_reads_its_value() {
            for (status, editable, expected) in [
                (Some(true), true, true),
                (None, true, true),
                (None, false, false),
                (Some(false), false, false),
            ] {
                let (protected, value) = field_value(status, editable, || {
                    panic!("unavailable field value was read")
                });
                assert_eq!((protected, value), (expected, None));
            }
            assert_eq!(
                field_value(Some(false), true, || Some("public".into())),
                (false, Some("public".into()))
            );
        }

        #[test]
        fn role_names_are_lower_case_control_types() {
            assert_eq!(role_name(ControlType::MenuItem), "menuitem");
            assert_eq!(role_name(ControlType::Button), "button");
        }

        // Only constructs the client and checks the null-handle guard: no window is read, no input is sent.
        #[test]
        fn real_source_refuses_null_handle_without_reading_anything() {
            let source = UiaTreeSource::new().expect("UI Automation client");
            assert_eq!(source.window_tree(0), Err(DesktopError::WindowUnavailable));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{UiNode, WindowInfo};

    #[test]
    fn fake_source_returns_inserted_trees_and_counts_calls() {
        let mut fake = FakeTreeSource::new();
        fake.insert(RawTree {
            window: WindowInfo {
                hwnd: 10,
                pid: 5,
                title: "T".into(),
            },
            root: UiNode::default(),
        });
        assert_eq!(fake.window_tree(10).map(|t| t.window.pid), Ok(5));
        assert_eq!(fake.window_tree(11), Err(DesktopError::WindowUnavailable));
        assert_eq!(fake.calls(), 2);
    }
}

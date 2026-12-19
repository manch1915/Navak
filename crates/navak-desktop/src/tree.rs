//! Plain-data model of a window's UI tree, independent of where it was read from.

pub(crate) use navak_core::desktop::line_control;

pub use navak_core::desktop::geometry::Rect;

/// One action a UI element advertises through its automation patterns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ElementAction {
    /// Invoke pattern (buttons, menu items).
    Invoke,
    /// Value pattern (edits, combo boxes).
    SetValue,
    /// Toggle pattern (check boxes).
    Toggle,
    /// SelectionItem pattern (list items, tabs).
    Select,
    /// ExpandCollapse pattern (menus, tree items).
    Expand,
    /// Scroll pattern (scrollable containers).
    Scroll,
}

impl ElementAction {
    /// Name used in the text tree and in tool arguments.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Invoke => "invoke",
            Self::SetValue => "set_value",
            Self::Toggle => "toggle",
            Self::Select => "select",
            Self::Expand => "expand",
            Self::Scroll => "scroll",
        }
    }
}

/// One element of the UI tree as read from the accessibility layer.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UiNode {
    /// Lower-case control type, e.g. `button`, `edit`, `menuitem`.
    pub role: String,
    /// Accessible name.
    pub name: String,
    /// Automation id set by the application developer, empty when absent.
    pub automation_id: String,
    /// Current value for elements with a value pattern; never filled for password fields.
    pub value: Option<String>,
    /// Bounding rectangle in physical pixels.
    pub rect: Rect,
    /// Whether the element accepts interaction.
    pub enabled: bool,
    /// Whether the element is scrolled or collapsed out of view.
    pub offscreen: bool,
    /// Whether the element holds protected content; its value is never read.
    pub password: bool,
    /// Patterns the element supports, sorted.
    pub actions: Vec<ElementAction>,
    /// Runtime id from the accessibility layer, used to find the element again.
    pub runtime_id: Vec<i32>,
    /// Child elements in tree order.
    pub children: Vec<UiNode>,
}

/// Identity of a top-level window, as seen by the service.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WindowInfo {
    /// Native window handle as an integer.
    pub hwnd: isize,
    /// Owning process id.
    pub pid: u32,
    /// Window title.
    pub title: String,
}

/// A window together with its UI tree.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RawTree {
    /// The window the tree was read from.
    pub window: WindowInfo,
    /// Root element (the window itself).
    pub root: UiNode,
}

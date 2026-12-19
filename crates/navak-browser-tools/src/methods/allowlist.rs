/// Who is asking for a method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// A tool call made on behalf of the agent.
    Agent,
    /// An action the owner started in the window, such as the element picker.
    Owner,
}

/// Methods the agent's tools may send.
const AGENT_METHODS: &[&str] = &[
    "Accessibility.enable",
    "Accessibility.getFullAXTree",
    "CSS.enable",
    "CSS.getComputedStyleForNode",
    "CSS.getMatchedStylesForNode",
    "DOM.describeNode",
    "DOM.enable",
    "DOM.focus",
    "DOM.getBoxModel",
    "DOM.getDocument",
    "DOM.scrollIntoViewIfNeeded",
    "DOMSnapshot.captureSnapshot",
    "Emulation.clearDeviceMetricsOverride",
    "Emulation.setDeviceMetricsOverride",
    "Emulation.setEmulatedMedia",
    "Emulation.setTouchEmulationEnabled",
    "Input.dispatchKeyEvent",
    "Input.dispatchMouseEvent",
    "Input.insertText",
    "Log.enable",
    "Network.enable",
    "Network.getResponseBody",
    "Page.captureScreenshot",
    "Page.enable",
    "Page.getFrameTree",
    "Page.getLayoutMetrics",
    "Page.getNavigationHistory",
    "Page.navigate",
    "Page.navigateToHistoryEntry",
    "Page.reload",
    "Page.setLifecycleEventsEnabled",
    "Runtime.enable",
];

/// Extra methods only an owner action may send: the agent cannot start the picker.
const OWNER_METHODS: &[&str] = &[
    "Overlay.disable",
    "Overlay.enable",
    "Overlay.setInspectMode",
];

/// Whether `caller` may send `method`.
pub fn is_allowed(caller: Caller, method: &str) -> bool {
    AGENT_METHODS.contains(&method) || (caller == Caller::Owner && OWNER_METHODS.contains(&method))
}

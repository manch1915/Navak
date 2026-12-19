// What the extension lets through, independent of the engine (defence in depth).
// The engine enforces site policy; this list only refuses things no Navak tool needs.

// CDP methods the engine may call on a tab. Everything else is refused here, before
// chrome.debugger sees it: cookies, storage, Browser.*, Target.*, script evaluation,
// download behaviour, request interception, debugger and tracing domains.
export const ALLOWED_CDP_METHODS = new Set([
  "Accessibility.enable",
  "Accessibility.disable",
  "Accessibility.getFullAXTree",
  "Accessibility.getPartialAXTree",
  "Accessibility.queryAXTree",
  "DOM.enable",
  "DOM.disable",
  "DOM.getDocument",
  "DOM.describeNode",
  "DOM.getBoxModel",
  "DOM.getContentQuads",
  "DOM.scrollIntoViewIfNeeded",
  "DOM.focus",
  "DOMSnapshot.captureSnapshot",
  "Input.dispatchMouseEvent",
  "Input.dispatchKeyEvent",
  "Input.insertText",
  "Page.enable",
  "Page.disable",
  "Page.navigate",
  "Page.reload",
  "Page.stopLoading",
  "Page.getFrameTree",
  "Page.getLayoutMetrics",
  "Page.getNavigationHistory",
  "Page.navigateToHistoryEntry",
  "Page.captureScreenshot",
  "Page.handleJavaScriptDialog",
  "Runtime.enable",
  "Runtime.disable",
  "Log.enable",
  "Log.disable",
  "Network.enable",
  "Network.disable",
  "Network.getResponseBody",
]);

export function isAllowedMethod(method) {
  return typeof method === "string" && ALLOWED_CDP_METHODS.has(method);
}

// Pages the debugger may attach to: ordinary web pages and the blank page of a new tab.
// Browser pages, other extensions, local files, the extension stores and data/javascript
// URLs are refused.
export function isDebuggableUrl(url) {
  if (url === "about:blank") return true;
  let parsed;
  try {
    parsed = new URL(url);
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return false;
  const host = parsed.hostname;
  if (host === "chromewebstore.google.com" || host === "microsoftedge.microsoft.com") return false;
  if (host === "chrome.google.com" && parsed.pathname.startsWith("/webstore")) return false;
  return true;
}

// Page.navigate may only go to ordinary web pages.
export function isNavigableUrl(url) {
  return url !== "about:blank" && isDebuggableUrl(url);
}

export const GROUP_COLORS = new Set([
  "grey", "blue", "red", "yellow", "green", "pink", "purple", "cyan", "orange",
]);

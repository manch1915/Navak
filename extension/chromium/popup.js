// Popup: link status, pairing confirmation, Stop and Resume.
const $ = (id) => document.getElementById(id);

const STATUS_KEYS = {
  connecting: "statusConnecting",
  connected: "statusConnected",
  stop_only: "statusStopOnly",
  reconnecting: "statusReconnecting",
  unavailable: "statusUnavailable",
  disconnected: "statusDisconnected",
  host_missing: "statusHostMissing",
  version_mismatch: "statusVersionMismatch",
};

// The packaged catalog also works when the extension runtime is unavailable.
const i18n = globalThis.chrome?.i18n;
const preferredLanguage = i18n?.getUILanguage?.() || navigator.language;
const language = preferredLanguage.toLowerCase().startsWith("ru") ? "ru" : "en";
document.documentElement.lang = language;
const fallback = i18n?.getMessage
  ? null
  : await fetch(`_locales/${language}/messages.json`).then((response) => response.json());
function msg(key, substitutions) {
  if (!fallback) return i18n.getMessage(key, substitutions);
  return fallback[key].message.replace("$COUNT$", substitutions?.[0] ?? "");
}

function setText(id, text) {
  // Preserve a selected pairing code and avoid repeating live announcements on refresh.
  const element = $(id);
  if (element.textContent !== text) element.textContent = text;
}

for (const el of document.querySelectorAll("[data-i18n]")) {
  el.textContent = msg(el.dataset.i18n);
}
$("reconnect").title = msg("reconnectButton");
$("reconnect").setAttribute("aria-label", msg("reconnectButton"));

// Keep an in-progress keyboard or pointer gesture attached to the decision it began on.
function bindDecision(id, key, parameters) {
  const button = $(id);
  if ((button.dataset.decision ?? "") === key) return;
  const next = button.cloneNode(true);
  next.dataset.decision = key;
  if (key) next.addEventListener("click", () => {
    if (next.isConnected) request(id, parameters);
  });
  const wasFocused = document.activeElement === button;
  button.replaceWith(next);
  if (wasFocused) $("status").focus();
}

function render(state) {
  const focused = document.activeElement;
  const known = state && !state.error && typeof state.stopped === "boolean"
    && Object.hasOwn(STATUS_KEYS, state.engine);
  const connected = known && state.engine === "connected";
  const stopped = known && state.stopped;
  const stopId = stopped && typeof state.stopId === "string" ? state.stopId : "";
  const code = connected && !stopped && !state.paired && typeof state.pairId === "string"
    && state.pairId && typeof state.pairCode === "string"
    && /^\d{4,8}$/.test(state.pairCode) ? state.pairCode : "";
  const resumeCode = connected && stopped && typeof state.resumeCode === "string" &&
    /^\d{8}$/.test(state.resumeCode) ? state.resumeCode : "";
  const nativeDecision = resumeCode && stopId && typeof state.resumeDecision === "string" ? state.resumeDecision : "";

  let statusKey = "statusRuntimeUnavailable";
  if (known) statusKey = STATUS_KEYS[state.engine];
  if (stopped) statusKey = "statusStopped";
  if (code && !stopped) statusKey = "pairTitle";
  setText("status", msg(statusKey));
  $("indicator").dataset.state = stopped ? "stopped" : code ? "pair" : connected ? "connected" : "offline";

  $("tabs").hidden = !known || !Number.isSafeInteger(state.owned) || state.owned < 0;
  const count = $("tabs").hidden ? "" : String(state.owned);
  setText("tabCount", count);
  setText("tabsLabel", count ? msg("tabsControlled", [count]) : "");

  const detail = known ? (!connected && state.lastError) : msg("statusRuntimeHint");
  $("error").hidden = !detail;
  setText("error", detail || "");
  bindDecision("pairAllow", code ? state.pairId : "", {code, pairId:state?.pairId});
  bindDecision("resume", resumeCode ? nativeDecision : stopId,
    nativeDecision ? {stopId,resumeDecision:nativeDecision} : {stopId});
  $("pair").hidden = !code && !resumeCode;
  $("pairAllow").hidden = Boolean(resumeCode);
  setText("pairCode", resumeCode || code);
  setText("resumeLabel", msg(resumeCode ? "resumePairButton" : "resumeButton"));
  if (resumeCode) $("resume").setAttribute("aria-describedby","pairCode pairHint");
  else $("resume").removeAttribute("aria-describedby");

  const canSend = typeof globalThis.chrome?.runtime?.sendMessage === "function";
  $("stop").hidden = Boolean(stopped);
  $("stop").disabled = !canSend;
  $("resume").hidden = !stopped;
  $("resume").disabled = resumeCode ? !nativeDecision : !stopId;
  $("reconnect").hidden = !canSend || connected || ["connecting", "reconnecting", "stop_only"].includes(state?.engine);
  $("reconnect").disabled = false;
  $("pairAllow").disabled = !code;
  if (focused?.closest("[hidden]")) $("status").focus();
}

let revision = 0;
let pending = false;

async function request(kind, extra) {
  if (kind === "status" && pending) return;
  const current = ++revision;
  pending = true;
  if (kind !== "status") {
    // Stop stays available even while another action is awaiting a reply.
    $("reconnect").disabled = true;
    $("pairAllow").disabled = true;
  }
  let state;
  try {
    state = await globalThis.chrome?.runtime?.sendMessage({ kind, ...extra });
  } catch {
    // A sleeping or reloaded worker can reject sendMessage.
  }
  if (current !== revision) return;
  pending = false;
  render(state);
}

async function showShortcut() {
  try {
    const commands = await globalThis.chrome?.commands?.getAll();
    const shortcut = commands?.find((c) => c.name === "stop-agent")?.shortcut;
    if (shortcut) {
      $("shortcut").textContent = shortcut;
      $("shortcut").hidden = false;
    }
  } catch {
    // A missing or unassigned shortcut leaves the Stop button available.
  }
}

const popupUrl = globalThis.chrome?.runtime?.getURL?.("popup.html");
if (location.href === popupUrl) {
  // Chromium can omit MessageSender.documentId for a toolbar popup. A separate
  // document load gives its messages and its registered context the same URL.
  const instance = new URL(popupUrl);
  instance.searchParams.set("instance", crypto.randomUUID());
  location.replace(instance.href);
} else {
  $("stop").addEventListener("click", () => request("stop"));
  $("reconnect").addEventListener("click", () => request("reconnect"));
  $("stop").disabled = typeof globalThis.chrome?.runtime?.sendMessage !== "function";
  setText("status", msg("statusChecking"));
  request("status");
  showShortcut();
  // The worker can disconnect or stop from the keyboard while the popup is open.
  setInterval(() => request("status"), 2000);
}

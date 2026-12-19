// Extension state that must survive the service worker being stopped and restarted.
// chrome.storage.session lives as long as the browser session and is not written to disk.

const KEY = "navak";

const state = {
  // tabId (string) -> session id that owns the tab.
  owners: {},
  // session id -> { groupId, title, color }.
  groups: {},
  // Only groups created by the native ownership channel are released on disconnect.
  nativeGroups: {},
  // Set by any stop (shortcut, popup, debugger bar); cleared only by the owner.
  stopped: true,
  stopReason: null,
  paired: false,
};

let lastWrite = Promise.resolve();
let stopId = crypto.randomUUID();
let linkGeneration = 0;

export async function load() {
  const stored = await chrome.storage.session.get(KEY);
  const saved = stored[KEY];
  // Older snapshots may predate Stop. A malformed decision is never consent.
  if (saved === undefined) state.stopped = false;
  else if (saved && typeof saved === "object" && !Array.isArray(saved)) {
    Object.assign(state, saved);
    // Offers from previous workers do not belong to this connection.
    delete state.pairCode;
    state.stopped = Object.hasOwn(saved, "stopped") && saved.stopped !== false;
    // A restarted worker cannot finish the previous connection's pairing.
    if (state.nativeResumePending) {
      state.stopped = true;
      state.paired = false;
      delete state.nativeResumePending;
    }
  }
  return state;
}

export function get() {
  return state;
}

function queueWrite(operation) {
  const write = lastWrite.then(operation);
  lastWrite = write.catch(() => {});
  return write;
}

export function save() {
  return queueWrite(() => chrome.storage.session.set({ [KEY]: structuredClone(state) }));
}

export function stop(reason) {
  stopId = crypto.randomUUID();
  delete state.nativeResumePending;
  state.stopped = true;
  state.stopReason = reason;
  return save();
}

export function currentStop() {
  return state.stopped ? stopId : null;
}

// The fresh grant has not arrived. Keep the acknowledged Stop, including its local ID.
export function cancelNativePair() {
  if (!state.nativeResumePending) return;
  delete state.nativeResumePending;
  state.stopped = true;
  state.stopReason = "engine";
  state.paired = false;
  return save();
}

// A popup displayed before this link changed cannot authorize its replacement.
export function invalidateResume() {
  linkGeneration++;
  if (state.stopped) {
    stopId = crypto.randomUUID();
  }
}

export function resume(id, notifyOwnerDecision, awaitNativePair = false) {
  return queueWrite(async () => {
    if (!state.stopped || id !== stopId) return false;
    const snapshot = { ...structuredClone(state), stopped: false, stopReason: null };
    if (awaitNativePair) snapshot.nativeResumePending = true;
    const link = linkGeneration;
    await chrome.storage.session.set({ [KEY]: snapshot });
    if (link !== linkGeneration || (awaitNativePair && id !== stopId)) {
      await chrome.storage.session.set({ [KEY]: structuredClone(state) });
      return false;
    }
    if (id !== stopId) return false;
    if (!notifyOwnerDecision()) {
      await chrome.storage.session.set({ [KEY]: structuredClone(state) });
      return false;
    }
    state.stopped = false;
    state.stopReason = null;
    if (awaitNativePair) state.nativeResumePending = true;
    return true;
  });
}

// Publish only after the final write, in the same turn as the last grant check.
export function finishNativePair(expectedStop, stillCurrent, publish) {
  const link = linkGeneration, generation = stopId;
  const valid = () => link === linkGeneration && generation === stopId && !state.stopped &&
    (expectedStop === null ? !state.nativeResumePending : state.nativeResumePending && stopId === expectedStop) &&
    stillCurrent();
  return queueWrite(async () => {
    if (!valid()) return;
    const snapshot = { ...structuredClone(state), paired:true };
    delete snapshot.nativeResumePending;
    await chrome.storage.session.set({[KEY]:snapshot});
    if (!valid()) {
      // A Stop or replacement took ownership while storage was pending.
      await chrome.storage.session.set({[KEY]:structuredClone(state)});
      return;
    }
    delete state.nativeResumePending;
    state.paired = true;
    publish();
  });
}

export function ownerOf(tabId) {
  return state.owners[String(tabId)] ?? null;
}

export function setOwner(tabId, session) {
  if (session) state.owners[String(tabId)] = session;
  else delete state.owners[String(tabId)];
}

export function tabsOf(session) {
  return Object.entries(state.owners)
    .filter(([, owner]) => owner === session)
    .map(([tab]) => Number(tab));
}

export function ownedCount() {
  return Object.keys(state.owners).length;
}

export function sessionOfGroup(groupId) {
  if (!Number.isInteger(groupId) || groupId < 0) return null;
  let owner = null;
  for (const [session, group] of Object.entries(state.groups)) {
    if (group?.groupId === groupId) {
      if (owner !== null) return null;
      owner = session;
    }
  }
  return owner;
}

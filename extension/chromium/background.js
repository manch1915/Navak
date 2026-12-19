// Service worker: the native port to Navak, CDP commands on the session's own tabs,
// tab groups per session, the toolbar badge and the stop switch.
//
// Every listener is registered synchronously at the top level, as MV3 requires for a
// worker that is woken up by events; each handler waits for `ready` before using state.

import * as P from "./protocol.js";
import { nativeTabs } from "./native-tabs.js";
import { networkLogEvent } from "./network-log.js";
import {
  GROUP_COLORS,
  isAllowedMethod,
  isDebuggableUrl,
  isNavigableUrl,
} from "./policy.js";
import * as S from "./state.js";

// Engine link as the popup shows it: connecting, connected, reconnecting, unavailable,
// disconnected, host_missing, version_mismatch.
let engine = "disconnected";
let lastError = null;
let port = null;
let pingTimer = null;
let pingSeq = 0;
let connectedAt = 0;
let parts = null;
let hostSupportsParts = false;
let hostSupportsDelivery = false;
let welcomed = false;
let pairedHere = false;
let nativePairingPort = false;
let nativeTabPort = false;
let nativeResumePort = false;
let nativeStopSequence = 0;
let nativeProtection = null;
let resumeOffer = null;
let reconnectStop = null;
let confirmedOffer = null;
let pendingPair = null;
let ownerLink = null;
let awaitingStopGuard = false;
let engineGeneration = 0;
const running = new Set();
const tabChannel = nativeTabs({
  openTab,
  releaseGroup: releaseSession,
  async releaseTab(group, tab) {
    if (S.ownerOf(tab) !== group) return;
    setOwner(tab, null);
    await Promise.all([S.save(), detach(tab)]);
    updateBadge();
  },
  post,
  permitted: () => nativePairingPort && nativeTabPort && pairedHere && !S.get().stopped,
});

function retireCommands(reportStop = false) {
  engineGeneration++;
  const pending = [...running];
  running.clear();
  if (reportStop) {
    for (const command of pending) post(P.fail(command.id, P.ERR.stopped));
  }
}

function resetTransport() {
  forgetResumeOffer();
  nativeResumePort = false;
  nativeProtection = null;
  tabChannel.retire();
  nativeTabPort = false;
  confirmedOffer = null;
  S.invalidateResume();
  pendingPair = null;
  ownerLink = null;
  awaitingStopGuard = false;
  retireCommands();
  parts?.discard();
  welcomed = false;
  pairedHere = false;
  detachAll();
}

// Debugger attachments and their idle deadlines.
const attached = new Set();
const attaching = new Set();
const detaching = new Map();
const idleTimers = new Map();

// Group changes observed before openTab has finished checking the new tab.
const groupingNow = new Map();

class CommandError extends Error {
  constructor(code, message) {
    super(message ?? code);
    this.code = code;
  }
}

const msg = (key, subs) => chrome.i18n.getMessage(key, subs) || key;

let initialization;
let started = false;
let startupStop = null;

function ready() {
  initialization ??= init().catch(error => {
    initialization = null;
    throw error;
  });
  return initialization;
}

// An alarm, popup or startup event can retry a transient storage failure.
void ready().catch(() => {});

async function init() {
  await chrome.alarms.create(P.RECONNECT_ALARM, { periodInMinutes: P.RECONNECT_PERIOD_MIN });
  await S.load();
  await tabChannel.retire();
  const state = S.get();
  for (const [session, group] of Object.entries(state.groups)) {
    const live = Number.isInteger(group?.groupId) && group.groupId >= 0
      ? await chrome.tabGroups.get(group.groupId).catch(() => null) : null;
    // Release marks the group grey with a localized title, even if its save fails.
    if (!live || live.id !== group.groupId ||
        (live.color === "grey" && live.title !== `Navak · ${group.title}`)) {
      delete state.groups[session];
    }
  }
  for (const [tab, session] of Object.entries(state.owners)) {
    const tabId = Number(tab);
    // Drop an attachment from the old worker even when its saved owner is stale.
    await chrome.debugger.detach({ tabId }).catch(() => {});
    const current = Object.hasOwn(state.groups, session) && await chrome.tabs.get(tabId).catch(() => null);
    if (!current || current.id !== tabId || !session || S.sessionOfGroup(current.groupId) !== session) {
      S.setOwner(tab, null);
    }
  }
  if (startupStop) await S.stop(startupStop);
  connect();
  updateBadge();
  started = true;
  startupStop = null;
}

// ---- Native port -------------------------------------------------------------------

function connect() {
  if (port) return;
  if (reconnectStop) {
    // A new hello must observe the restored Stop. An alarm can retry a failed write.
    if (!reconnectStop.saving) holdReconnect(S.save());
    void reconnectStop.saving.then(connect, () => {});
    return;
  }
  try {
    port = chrome.runtime.connectNative(P.HOST_NAME);
  } catch (e) {
    lastError = String(e?.message ?? e);
    engine = "host_missing";
    updateBadge();
    return;
  }
  engine = "connecting";
  lastError = null;
  connectedAt = Date.now();
  const source = port;
  nativeStopSequence = 0;
  nativePairingPort = false;
  hostSupportsParts = false;
  hostSupportsDelivery = false;
  parts = new P.CommandParts((id) => {
    if (source === port) post(P.fail(id, P.ERR.badRequest, "incomplete command transfer"));
  });
  resetTransport();
  source.onMessage.addListener((msg) => onHostMessage(msg, source));
  source.onDisconnect.addListener(() => { if (source === port) onHostDisconnect(); });
  post(P.hello(chrome.runtime.getManifest().version, browserName(), S.currentStop()));
  pingTimer = setInterval(() => post({ type: "ping", id: ++pingSeq }), P.PING_INTERVAL_MS);
  updateBadge();
}

function onHostDisconnect() {
  resetTransport();
  parts = null;
  hostSupportsParts = false;
  hostSupportsDelivery = false;
  lastError = chrome.runtime.lastError?.message ?? null;
  port = null;
  clearInterval(pingTimer);
  pingTimer = null;
  if (lastError && /not found|forbidden/i.test(lastError)) engine = "host_missing";
  else if (engine !== "unavailable" && engine !== "version_mismatch") engine = "disconnected";
  updateBadge();
  // A link that lived a while broke for a reason worth retrying at once (engine restart,
  // host crash); a host that exits straight away waits for the alarm instead of looping.
  if (Date.now() - connectedAt > 10_000) setTimeout(connect, 1_000);
}

function post(message) {
  if (!port || (nativePairingPort && (message.type === "event" || message.type === "res"))) return false;
  try {
    port.postMessage(message);
    return true;
  } catch {
    // The port is closing; onDisconnect will follow.
    return false;
  }
}

async function onHostMessage(message, source) {
  await ready();
  if (source !== port) return;
  if (nativePairingPort && ["transport", "cmd", "cmd_delivery", "cmd_part"].includes(message?.type)) return;
  if (message?.type === "cmd_delivery") {
    if (!hostSupportsDelivery || !parts.beginDelivery(message)) return;
    if (!hostSupportsParts || !pairedHere || S.get().stopped) {
      const id = parts.discard();
      post(P.fail(id, S.get().stopped ? P.ERR.stopped : P.ERR.badRequest));
    }
    return;
  }
  // Once negotiated, only a body bound to accepted metadata can dispatch a command.
  if (hostSupportsDelivery && message?.type === "cmd") return;
  if (message?.type === "cmd_part") {
    if (parts.retired(message.transfer)) return;
    const id = hostSupportsDelivery ? parts.deliveryId(message.transfer) : message.id;
    if (hostSupportsDelivery && id === undefined) return;
    if (!hostSupportsParts || !pairedHere || S.get().stopped) {
      parts.discard(message.transfer);
      post(P.fail(id, S.get().stopped ? P.ERR.stopped : P.ERR.badRequest));
      return;
    }
    try {
      message = parts.push(message, hostSupportsDelivery);
    } catch {
      post(P.fail(id, P.ERR.badRequest, "invalid command fragment"));
      return;
    }
    if (!message) return;
    if (hostSupportsDelivery) message.id = id;
  }
  const s = S.get();
  switch (message?.type) {
    case "transport":
      if (message.capability === P.COMMAND_PARTS) hostSupportsParts = true;
      if (message.capability === P.COMMAND_DELIVERY) hostSupportsDelivery = true;
      break;
    case "status":
      if (message.engine !== "connected") resetTransport();
      if (engine === "reconnecting" && message.engine === "connected") {
        post(P.hello(chrome.runtime.getManifest().version, browserName(), S.currentStop()));
      }
      engine = String(message.engine ?? "disconnected");
      break;
    case "welcome":
      resetTransport();
      if (message.proto !== P.PROTOCOL_VERSION) {
        engine = "version_mismatch";
        port?.disconnect();
        port = null;
        clearInterval(pingTimer);
        break;
      }
      engine = "connected";
      welcomed = true;
      // A second welcome on the same native connection cannot grant generic data access.
      nativePairingPort ||= message.native_pairing === true;
      nativeTabPort = message.native_pairing === true && message.native_tabs === true;
      nativeResumePort = message.native_pairing === true && message.native_resume === true;
      pairedHere = !nativeResumePort && !nativeTabPort && message.paired === true;
      ownerLink = message.owner_link;
      if (pairedHere && s.stopped) reportStopped();
      s.paired = pairedHere;
      await S.save();
      break;
    case "pair":
      if (!welcomed) break;
      forgetResumeOffer();
      confirmedOffer = null;
      tabChannel.retire();
      awaitingStopGuard = false;
      pendingPair = null;
      pairedHere = false;
      s.paired = false;
      S.invalidateResume();
      ownerLink = null;
      retireCommands();
      detachAll();
      parts.discard();
      if (!s.stopped && typeof message.code === "string" && /^\d{4,8}$/.test(message.code)) {
        if (!nativePairingPort || (typeof message.offer === "string" &&
            /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(message.offer))) {
          pendingPair = {code:message.code, id:crypto.randomUUID(), offer:nativePairingPort ? message.offer : null};
        }
      }
      await S.save();
      break;
    case "native_tab_command":
      if (nativeTabPort) await tabChannel.command(message.command);
      break;
    case "paired":
      if (!welcomed || ((nativeTabPort || nativeResumePort) && (!confirmedOffer || message.grant !== confirmedOffer))) break;
      if (nativeResumePort && (s.stopped || (resumeOffer && !resumeOffer.applied))) break;
      if (nativeResumePort && pairedHere) break;
      if (nativeResumePort) {
        const offer = resumeOffer;
        const current = () => source === port && nativeResumePort && !pairedHere &&
          resumeOffer === offer && confirmedOffer === message.grant;
        try {
          await S.finishNativePair(offer?.stopId ?? null, current, () => {
            resumeOffer = null;
            publishPair(message);
          });
        } catch (error) {
          if (current()) {
            // Closing this exact port also retires its staged grant at the engine.
            if (!s.nativeResumePending) holdReconnect(S.stop("engine"));
            onHostDisconnect();
            source.disconnect();
          }
          throw error;
        }
        break;
      }
      publishPair(message);
      await S.save();
      break;
    case "stop_guard":
      if (pairedHere && awaitingStopGuard && S.currentStop() === message.stop_id &&
          typeof message.owner_link === "string") {
        ownerLink = message.owner_link;
        awaitingStopGuard = false;
      }
      break;
    case "cmd": {
      if (!pairedHere || s.stopped) {
        post(P.fail(message.id, s.stopped ? P.ERR.stopped : P.ERR.badRequest));
        break;
      }
      const generation = engineGeneration;
      const command = {
        id: message.id,
        tabs: new Set(),
        check(tabId) {
          if (!running.has(command)) throw new CommandError(P.ERR.stopped);
          if (tabId !== undefined) {
            requireOwner(tabId, message.session);
            command.tabs.add(tabId);
          }
        },
      };
      running.add(command);
      try {
        const result = await handleCommand(message, command);
        if (running.has(command) && source === port && generation === engineGeneration) post(result);
      } finally {
        running.delete(command);
      }
      break;
    }
    case "protective_stop":
      if ((!nativePairingPort && engine !== "stop_only") || typeof message.receipt !== "string" || message.receipt.length > 128) break;
      if (nativeResumePort) {
        await applyNativeStop(source, message.receipt);
        break;
      }
      await stopAll("engine", false);
      if (source === port && S.get().stopped) post({ type: "stop_applied", receipt: message.receipt });
      break;
    case "native_resume_offer":
      if (nativeResumePort) showResumeOffer(source, message.ticket);
      break;
    case "native_resume_clear":
      if (nativeResumePort) forgetResumeOffer();
      break;
    case "native_resume_apply":
      if (nativeResumePort) await applyResumeOffer(source, message.ticket);
      break;
    case "stop":
      ownerLink = message.owner_link;
      awaitingStopGuard = false;
      await stopAll(String(message.reason ?? "engine"), false);
      break;
    default:
      // pong, error and anything newer: nothing to do here.
      break;
  }
  updateBadge();
}

function browserName() {
  const brands = navigator.userAgentData?.brands ?? [];
  return brands.some((b) => b.brand === "Microsoft Edge") ? "edge" : "chrome";
}

// ---- Commands from the engine --------------------------------------------------------

async function handleCommand(message, command) {
  const { id, method, session, tab } = message;
  const { check } = command;
  const params = message.params ?? {};
  if (S.get().stopped) return P.fail(id, P.ERR.stopped);
  try {
    if (typeof session !== "string" || session === "") {
      throw new CommandError(P.ERR.badRequest, "session required");
    }
    switch (method) {
      case "navak.openTab":
        return P.ok(id, await openTab(session, params, check));
      case "navak.closeTab":
        requireOwner(tab, session);
        await chrome.tabs.remove(tab);
        return P.ok(id);
      case "navak.listTabs":
        return P.ok(id, { tabs: await listTabs(session, command) });
      case "navak.detach":
        requireOwner(tab, session);
        await detach(tab);
        return P.ok(id);
      case "navak.releaseSession":
        await releaseSession(session, check);
        return P.ok(id);
      default:
        requireOwner(tab, session);
        return P.ok(id, await cdp(tab, method, params, check));
    }
  } catch (e) {
    if (e instanceof CommandError) return P.fail(id, e.code, e.message);
    return P.fail(id, P.ERR.cdp, String(e?.message ?? e));
  }
}

function requireOwner(tab, session) {
  if (!Number.isInteger(tab)) throw new CommandError(P.ERR.badRequest, "tab required");
  if (S.ownerOf(tab) !== session) throw new CommandError(P.ERR.notOwner);
}

function setOwner(tabId, session) {
  if (S.ownerOf(tabId) === session) return;
  S.setOwner(tabId, session);
  // A later transfer back to the same session must not revive a pending read.
  for (const command of running) {
    if (command.tabs.has(tabId)) {
      running.delete(command);
      post(P.fail(command.id, P.ERR.notOwner));
    }
  }
}

async function cdp(tab, method, params, check) {
  if (typeof method !== "string" || !method.includes(".")) {
    throw new CommandError(P.ERR.unknown, String(method));
  }
  check(tab);
  if (!isAllowedMethod(method)) throw new CommandError(P.ERR.notAllowed, method);
  const info = await chrome.tabs.get(tab);
  check(tab);
  if (!isDebuggableUrl(info.url || info.pendingUrl || "")) throw new CommandError(P.ERR.badUrl);
  if (method === "Page.navigate" && !isNavigableUrl(params.url)) {
    throw new CommandError(P.ERR.badUrl, String(params.url));
  }
  await ensureAttached(tab, check);
  check(tab);
  scheduleIdleDetach(tab);
  const result = await chrome.debugger.sendCommand({ tabId: tab }, method, params);
  check(tab);
  scheduleIdleDetach(tab);
  return result ?? {};
}

async function openTab(session, params, check) {
  const url = params.url ?? "about:blank";
  if (url !== "about:blank" && !isNavigableUrl(url)) throw new CommandError(P.ERR.badUrl, url);
  // In the background: the agent must not take focus from the owner.
  const tab = await chrome.tabs.create({ url, active: false });
  check();
  const opening = { session };
  groupingNow.set(tab.id, opening);
  try {
    const group = await addToGroup(session, tab.id, params.title, params.color, check);
    check();
    const current = await chrome.tabs.get(tab.id).catch(() => null);
    check();
    if (!current || current.id !== tab.id || current.groupId !== group || S.sessionOfGroup(group) !== session ||
        opening.interrupted || (opening.group !== undefined && opening.group !== group)) {
      throw new CommandError(P.ERR.notOwner);
    }
    setOwner(tab.id, session);
    check(tab.id);
  } finally {
    groupingNow.delete(tab.id);
  }
  await S.save();
  updateBadge();
  return { tab: tab.id };
}

async function addToGroup(session, tabId, title, color, check) {
  const s = S.get();
  const known = s.groups[session];
  if (known) {
    try {
      return await chrome.tabs.group({ groupId: known.groupId, tabIds: [tabId] });
    } catch {
      // A closed or cross-window group may be replaced while this tab is still ungrouped.
      check();
      const current = await chrome.tabs.get(tabId).catch(() => null);
      const opening = groupingNow.get(tabId);
      if (current?.id !== tabId || current.groupId !== -1 || opening.interrupted || opening.group !== undefined) {
        throw new CommandError(P.ERR.notOwner);
      }
    }
  }
  check();
  const groupId = await chrome.tabs.group({ tabIds: [tabId] });
  check();
  const name = String(title ?? known?.title ?? session).slice(0, 60);
  const groupColor = GROUP_COLORS.has(color) ? color : (known?.color ?? "blue");
  s.groups[session] = { groupId, title: name, color: groupColor };
  await chrome.tabGroups.update(groupId, {
    title: `Navak · ${name}`,
    color: groupColor,
    collapsed: false,
  });
  return groupId;
}

async function listTabs(session, command) {
  const { check } = command;
  const out = [];
  const tabs = S.tabsOf(session);
  for (const tabId of tabs) check(tabId);
  for (const tabId of tabs) {
    check();
    try {
      const t = await chrome.tabs.get(tabId);
      check(tabId);
      out.push({ tab: tabId, url: t.url ?? "", title: t.title ?? "", attached: attached.has(tabId) });
    } catch (error) {
      if (error instanceof CommandError) throw error;
      check();
      command.tabs.delete(tabId);
      setOwner(tabId, null);
    }
  }
  await S.save();
  check();
  return out.filter((item) => S.ownerOf(item.tab) === session);
}

async function releaseSession(session, check) {
  const s = S.get();
  const tabs = S.tabsOf(session);
  const group = s.groups[session];
  delete s.groups[session];
  for (const tabId of tabs) setOwner(tabId, null);
  // Mark the browser group independently of storage so a failed save need not revive it.
  const marked = group && chrome.tabGroups
    .update(group.groupId, { color: "grey", title: msg("groupReleased", [group.title]) })
    .catch(() => {});
  try {
    await Promise.all([S.save(), ...tabs.map(detach)]);
  } finally {
    await marked;
    updateBadge();
  }
  check();
}

// ---- Debugger sessions ---------------------------------------------------------------

async function ensureAttached(tabId, check) {
  if (detaching.has(tabId)) {
    await detaching.get(tabId);
    check(tabId);
  }
  if (attached.has(tabId)) return;
  if (attaching.has(tabId)) throw new CommandError(P.ERR.cdp, "attachment pending");
  attaching.add(tabId);
  try {
    await chrome.debugger.attach({ tabId }, "1.3");
    try {
      check(tabId);
    } catch (error) {
      // The browser finished attaching after Stop, disconnect or a handover.
      await chrome.debugger.detach({ tabId }).catch(() => {});
      throw error;
    }
  } finally {
    attaching.delete(tabId);
  }
  attached.add(tabId);
  scheduleIdleDetach(tabId);
  updateBadge();
}

async function detach(tabId) {
  if (detaching.has(tabId)) return detaching.get(tabId);
  if (!attached.delete(tabId)) return;
  clearIdleDetach(tabId);
  const pending = chrome.debugger.detach({ tabId }).catch(() => {});
  detaching.set(tabId, pending);
  try {
    await pending;
  } finally {
    detaching.delete(tabId);
  }
}

function detachAll() {
  for (const tabId of [...attached]) detach(tabId);
}

function clearIdleDetach(tabId) {
  clearTimeout(idleTimers.get(tabId));
  idleTimers.delete(tabId);
}

function scheduleIdleDetach(tabId) {
  if (!attached.has(tabId)) return;
  clearIdleDetach(tabId);
  const timer = setTimeout(() => {
    if (idleTimers.get(tabId) === timer) void detach(tabId);
  }, P.IDLE_DETACH_MS);
  idleTimers.set(tabId, timer);
}

// ---- Stop and resume -----------------------------------------------------------------

function publishPair(message) {
  parts.discard();
  retireCommands();
  awaitingStopGuard = false;
  pairedHere = true;
  S.invalidateResume();
  ownerLink = message.owner_link;
  if (S.get().stopped) reportStopped();
  S.get().paired = true;
  if (nativeTabPort) tabChannel.pair(message.grant);
  pendingPair = null;
}

function holdReconnect(write) {
  const barrier = {saving:write};
  reconnectStop = barrier;
  void write.then(() => {
    if (reconnectStop === barrier) reconnectStop = null;
  }, () => { barrier.saving = null; });
}

function sameTicket(ticket, current) {
  return !!ticket && !!current && Object.keys(ticket).length === 2 &&
    ticket.id === current.id && ticket.code === current.code;
}

function forgetResumeOffer() {
  if (resumeOffer && confirmedOffer === resumeOffer.ticket.id) confirmedOffer = null;
  resumeOffer = null;
  if (S.get().nativeResumePending) {
    pairedHere = false;
    holdReconnect(S.cancelNativePair());
  }
}

async function applyNativeStop(source, receipt) {
  if (!receipt) return;
  let protection = nativeProtection;
  if (!protection || protection.receipt !== receipt) {
    protection = {receipt};
    nativeProtection = protection;
    protection.saved = stopAll("engine", false);
    protection.stopId = S.currentStop();
  }
  try {
    await protection.saved;
  } catch (error) {
    if (nativeProtection === protection) nativeProtection = null;
    throw error;
  }
  if (nativeProtection === protection && source === port && S.currentStop() === protection.stopId) {
    if (post({type:"stop_applied", receipt})) protection.applied = true;
  }
}

function showResumeOffer(source, ticket) {
  if (sameTicket(ticket, resumeOffer?.ticket)) return;
  forgetResumeOffer();
  const stopId = S.currentStop();
  if (!stopId || !nativeProtection?.applied || nativeProtection.stopId !== stopId ||
      !ticket || Object.keys(ticket).length !== 2 ||
      typeof ticket?.id !== "string" || !/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(ticket.id) ||
      typeof ticket.code !== "string" || !/^\d{8}$/.test(ticket.code)) return;
  resumeOffer = {source, stopId, ticket:{id:ticket.id, code:ticket.code}, buttons:new Map()};
}

function isPopupUrl(url) {
  const base = chrome.runtime.getURL("popup.html");
  if (url === base) return true;
  const prefix = base + "?instance=";
  return typeof url === "string" && url.startsWith(prefix) &&
    /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(url.slice(prefix.length));
}

async function popupDocument(sender) {
  if (sender.tab || (sender.frameId != null && sender.frameId !== 0)) return null;
  if (!sender.documentId && sender.url === chrome.runtime.getURL("popup.html")) return null;
  try {
    const contexts = await chrome.runtime.getContexts({contextTypes:["POPUP"], documentUrls:[sender.url]});
    if (contexts.length !== 1) return null;
    const [context] = contexts;
    if (context.contextType !== "POPUP" || context.documentUrl !== sender.url ||
        typeof context.documentId !== "string" || !context.documentId) return null;
    if (sender.documentId && sender.documentId !== context.documentId) return null;
    return context.documentId;
  } catch {
    return null;
  }
}

function resumeButton(offer, documentId) {
  if (!offer || offer.confirmed || !documentId || offer.stopId !== S.currentStop()) return null;
  if (!offer.buttons.has(documentId)) {
    // Keep only currently useful popup decisions on a long-lived offer.
    if (offer.buttons.size >= 8) offer.buttons.delete(offer.buttons.keys().next().value);
    offer.buttons.set(documentId, crypto.randomUUID());
  }
  return offer.buttons.get(documentId);
}

async function applyResumeOffer(source, ticket) {
  const offer = resumeOffer;
  if (!offer?.confirmed || offer.source !== source || !sameTicket(ticket, offer.ticket)) return;
  const ack = () => post({type:"native_resume_applied",ticket:offer.ticket});
  if (offer.applied) {
    if (S.get().nativeResumePending) ack();
    return;
  }
  if (offer.applying || offer.stopId !== S.currentStop()) return;
  offer.applying = true;
  try {
    await S.resume(offer.stopId, () => {
      if (resumeOffer !== offer || source !== port || !ack()) return false;
      offer.applied = true;
      confirmedOffer = offer.ticket.id;
      return true;
    }, true);
  } finally { offer.applying = false; }
}

function ownerStop(reason) {
  if (started) return stopAll(reason);
  // Preserve the owner's decision until the old state can be read and updated.
  startupStop ??= reason;
  return ready();
}

async function stopAll(reason, tellEngine = true) {
  resumeOffer = null;
  if (nativeResumePort) {
    pairedHere = false;
    S.get().paired = false;
  }
  const interrupted = parts?.discard();
  const pendingPairWrite = S.get().nativeResumePending || reconnectStop;
  const saved = S.stop(reason);
  if (pendingPairWrite) holdReconnect(saved);
  const released = tabChannel.retire();
  confirmedOffer = null;
  pendingPair = null;
  retireCommands(true);
  if (interrupted !== undefined) post(P.fail(interrupted, P.ERR.stopped));
  detachAll();
  if (tellEngine) {
    awaitingStopGuard = Boolean(ownerLink);
    const message = { ...P.stop(reason), stop_id: S.currentStop() };
    if (nativeResumePort && nativeStopSequence === Number.MAX_SAFE_INTEGER) {
      // A replacement hello carries the saved Stop and starts a fresh sequence.
      port.disconnect();
    } else {
      if (nativeResumePort) message.native_stop_sequence = ++nativeStopSequence;
      post(message);
    }
  }
  else reportStopped();
  updateBadge();
  await Promise.all([saved, released]);
}

function reportStopped() {
  if (ownerLink) post({ type: "stop_state", stop_id: S.currentStop(), owner_link: ownerLink });
}

// ---- Badge ---------------------------------------------------------------------------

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

function updateBadge() {
  const s = S.get();
  const count = S.ownedCount();
  let text = "";
  let color = "#5f6368";
  let textColor = "#ffffff";
  let title = msg(STATUS_KEYS[engine] ?? "statusDisconnected");
  if (s.stopped) {
    text = "■";
    color = "#d93025";
    title = msg("statusStopped");
  } else if (pendingPair) {
    text = "?";
    color = "#f29900";
    textColor = "#202124";
    title = msg("pairTitle");
  } else if (engine === "connected" && count > 0) {
    text = `●${count}`;
    color = "#1a73e8";
    title = msg("tabsControlled", [String(count)]);
  }
  chrome.action.setBadgeText({ text });
  chrome.action.setBadgeBackgroundColor({ color });
  chrome.action.setBadgeTextColor?.({ color: textColor });
  chrome.action.setTitle({ title });
}

// ---- Browser events ------------------------------------------------------------------

function observationGeneration() {
  return pairedHere && !nativePairingPort && !S.get().stopped ? engineGeneration : null;
}

function tabEvent(generation, tabId, type, params) {
  if (generation !== null && generation === observationGeneration()) {
    post(P.event(tabId, type, params));
  }
}

chrome.debugger.onEvent.addListener((source, method, params) => {
  const generation = observationGeneration();
  const tabId = source.tabId;
  if (generation === null || tabId === undefined || !attached.has(tabId)) return;
  if (S.ownerOf(tabId) === null) return;
  if (method.startsWith("Network.")) {
    params = networkLogEvent(method, params);
    if (!params) return;
  }
  tabEvent(generation, tabId, "cdp", { method, params });
});

chrome.debugger.onDetach.addListener(async (source, reason) => {
  const generation = engineGeneration;
  const observation = observationGeneration();
  if (!started && source.tabId !== undefined && reason === "canceled_by_user") {
    await ownerStop("debugger_bar");
    return;
  }
  const tracked = attached.has(source.tabId);
  await ready();
  const tabId = source.tabId;
  if (tabId === undefined) return;
  if (generation === engineGeneration) {
    attached.delete(tabId);
    clearIdleDetach(tabId);
  }
  if (tracked) tabEvent(observation, tabId, "detached", { reason });
  // "Cancel" on the browser's debugging bar is the owner's emergency stop.
  if (reason === "canceled_by_user") await stopAll("debugger_bar");
  updateBadge();
});

chrome.tabs.onRemoved.addListener(async (tabId) => {
  const mark = tabChannel.observe();
  const former = S.ownerOf(tabId);
  const generation = observationGeneration();
  await ready();
  const opening = groupingNow.get(tabId);
  if (opening) opening.interrupted = true;
  if (S.ownerOf(tabId) === null) return;
  attached.delete(tabId);
  clearIdleDetach(tabId);
  setOwner(tabId, null);
  tabChannel.closed(mark, tabId, former);
  await S.save();
  tabEvent(generation, tabId, "closed");
  updateBadge();
});

chrome.tabs.onUpdated.addListener(async (tabId, change) => {
  const mark = tabChannel.observe();
  const generation = observationGeneration();
  await ready();
  const owner = S.ownerOf(tabId);
  let next = owner;
  if (change.groupId !== undefined) {
    next = S.sessionOfGroup(change.groupId);
    const opening = groupingNow.get(tabId);
    if (opening) {
      if (opening.group !== undefined && opening.group !== change.groupId) opening.interrupted = true;
      opening.group = change.groupId;
      // The initial join is committed by openTab. Honour any later handover immediately.
      if (!opening.interrupted && owner === null && next === opening.session) next = null;
    }
  }
  if (next !== owner) {
    // Dragging into a session's group hands over a tab; dragging out takes it away.
    setOwner(tabId, next);
    if (owner !== null) void detach(tabId);
    tabChannel.moved(mark, tabId, owner, next);
    tabEvent(generation, tabId, next ? "moved" : "released", { from: owner, to: next });
    updateBadge();
  }
  if (change.url !== undefined && owner !== null && next !== null) {
    // Report navigation only after the engine knows which session now owns it.
    tabEvent(generation, tabId, "navigated", { url: change.url });
    if (attached.has(tabId) && !isDebuggableUrl(change.url)) await detach(tabId);
  }
  if (next !== owner) await S.save();
});

chrome.tabGroups.onRemoved.addListener(async (group) => {
  const mark = tabChannel.observe();
  await ready();
  const session = S.sessionOfGroup(group.id);
  if (session !== null) {
    if (Object.hasOwn(S.get().nativeGroups, session)) {
      for (const tab of S.tabsOf(session)) {
        setOwner(tab, null);
        tabChannel.moved(mark, tab, session, null);
        void detach(tab);
      }
    }
    delete S.get().groups[session];
    await S.save();
  }
});

chrome.commands.onCommand.addListener(async (command) => {
  if (command === "stop-agent") await ownerStop("shortcut");
});

chrome.alarms.onAlarm.addListener(async (alarm) => {
  await ready();
  if (alarm.name === P.RECONNECT_ALARM) connect();
});

chrome.runtime.onStartup.addListener(() => ready());
chrome.runtime.onInstalled.addListener(() => ready());

// ---- Popup ---------------------------------------------------------------------------

chrome.runtime.onMessage.addListener((request, sender, sendResponse) => {
  // Only our own popup talks to the worker; there are no content scripts, but a check
  // here keeps it that way if one is ever added.
  if (sender.id !== chrome.runtime.id || !isPopupUrl(sender.url)) {
    return false;
  }
  onPopupRequest(request, sender).then(sendResponse, (e) => sendResponse({ error: String(e) }));
  return true;
});

async function onPopupRequest(request, sender) {
  const source = port;
  if (request?.kind === "stop") await ownerStop("popup");
  else await ready();
  const lookup = nativeResumePort && source === port && request?.kind !== "stop";
  const verified = lookup ? await popupDocument(sender) : null;
  const samePort = source !== null && port === source;
  const documentId = samePort ? verified : null;
  const s = S.get();
  switch (request?.kind) {
    case "resume": {
      if (!samePort) break;
      if (nativeResumePort) {
        const offer = resumeOffer;
        if (offer && !offer.confirmed && offer.source === port && offer.stopId === S.currentStop() &&
            offer.stopId === request.stopId && documentId &&
            request.resumeDecision && offer.buttons.get(documentId) === request.resumeDecision &&
            post({type:"native_resume_confirm",ticket:offer.ticket})) offer.confirmed = true;
      } else if (pairedHere && !nativePairingPort && !awaitingStopGuard) {
        await S.resume(request.stopId, () =>
          post({ type: "resume", by: "owner", stop_id: request.stopId, owner_link: ownerLink }));
      }
      break;
    }
    case "pairAllow":
      if (samePort && welcomed && (!nativeResumePort || documentId) && !s.stopped && !pairedHere && pendingPair &&
          request.pairId === pendingPair.id && request.code === pendingPair.code) {
        const {code, offer} = pendingPair;
        pendingPair = null;
        if (post(offer ? {type:"pair_confirm", code, offer} : {type:"pair_confirm", code})) confirmedOffer = offer;
      }
      break;
    case "reconnect":
      connect();
      break;
    default:
      break;
  }
  updateBadge();
  const decision = nativeResumePort ? resumeButton(resumeOffer, documentId) : null;
  return {
    engine,
    lastError,
    stopped: s.stopped,
    stopId: decision || (pairedHere && !nativePairingPort && !awaitingStopGuard) ? S.currentStop() : null,
    resumeDecision: decision,
    resumeCode: nativeResumePort && s.stopped && documentId ? resumeOffer?.ticket.code ?? null : null,
    stopReason: s.stopReason,
    owned: S.ownedCount(),
    attached: attached.size,
    pairCode: pendingPair?.code ?? null,
    pairId: pendingPair?.id ?? null,
    paired: pairedHere,
  };
}

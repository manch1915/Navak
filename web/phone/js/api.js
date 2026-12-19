// HTTPS pairing, device verification, session pages and plain-text messages.
// The in-page demo has its own simulated socket for live events and writes.

import { DemoSocket, demoPair } from './demo.js';

const CLIENT_VERSION = '0.1.0';
const PROTOCOL = { major: 1, minor: 33 };
const CALL_TIMEOUT_MS = 20000;
const HEARTBEAT_MS = 25000;
const BACKOFF_MS = [1000, 2000, 4000, 8000, 15000, 30000];
const STORAGE_KEY = 'navak.device';

/** Error from the engine or from the link. `code` is the protocol error code or `timeout` / `link_lost`. */
export class ApiError extends Error {
  constructor(code, message) {
    super(message || code);
    this.code = code;
  }
}

// The cookie and this origin's proof are complementary halves of the credential.
const hex128 = value => typeof value === 'string' && /^[0-9a-f]{32}$/.test(value);
const stores = ['localStorage', 'sessionStorage'];
let temporaryDevice = null;

export function sameDevice(a, b) {
  return a && b && a.device_id === b.device_id && a.origin_proof === b.origin_proof;
}

function readStored(storage) {
  const raw = storage.getItem(STORAGE_KEY);
  if (raw === null) return null;
  let saved;
  try { saved = JSON.parse(raw); } catch { /* discard malformed or legacy storage */ }
  if (saved && hex128(saved.device_id) && hex128(saved.origin_proof) && typeof saved.name === 'string' &&
      Object.keys(saved).every(key => ['device_id', 'origin_proof', 'name'].includes(key))) return saved;
  storage.removeItem(STORAGE_KEY);
  return null;
}

export const device = {
  load() {
    // A tab-only marker exists when writing to localStorage failed. Inspect both
    // stores so that old full tokens are removed even if the other store is valid.
    let found = null;
    for (const key of stores) {
      try { found = readStored(globalThis[key]) || found; } catch { /* storage is blocked */ }
    }
    return temporaryDevice || found;
  },
  save({ device_id, origin_proof, name }) {
    if (!hex128(device_id) || !hex128(origin_proof) || typeof name !== 'string') throw new ApiError('failed');
    const marker = { device_id, origin_proof, name };
    // The session store is strictly a fallback. Remove its old value when
    // persistent storage works again, or it could shadow a newer grant.
    this.clear();
    for (const key of stores) {
      try {
        globalThis[key].setItem(STORAGE_KEY, JSON.stringify(marker));
        return;
      } catch { /* try the next store */ }
    }
    temporaryDevice = marker;
  },
  clear(expected) {
    if (!expected || sameDevice(expected, temporaryDevice)) temporaryDevice = null;
    for (const key of stores) {
      try {
        const storage = globalThis[key];
        if (!expected || sameDevice(expected, readStored(storage))) storage.removeItem(STORAGE_KEY);
      } catch { /* storage is blocked */ }
    }
  },
};

/** Verify both halves before opening a session. A newer tab's grant wins even
 * when the engine's answer for the previous marker arrives afterwards. */
export async function restoreDevice(signal) {
  for (let marker = device.load(); marker; marker = device.load()) {
    let info;
    try {
      info = await verifyDevice(marker, signal);
    } catch (error) {
      signal?.throwIfAborted();
      if (!sameDevice(device.load(), marker)) continue;
      if (error.code === 'unauthorized') device.clear(marker);
      throw error;
    }
    if (!sameDevice(device.load(), marker)) continue;
    if (info?.device_id !== marker.device_id || typeof info.name !== 'string' || !Array.isArray(info.scopes) ||
        !info.scopes.every(scope => ['read', 'send', 'approve'].includes(scope))) throw new ApiError('failed');
    return { ...marker, scopes: info.scopes };
  }
  return null;
}

async function verifyDevice(marker, signal) {
  const hello = { id: 1, method: 'hello', params: {
    protocol_version: PROTOCOL, client_name: 'navak-phone', client_version: CLIENT_VERSION,
  } };
  let welcome;
  try {
    welcome = await deviceRequest('/v1/device', marker, signal, hello);
  } catch (error) {
    // Engines with only the original GET endpoint return 404 for this POST.
    if (error.code !== 'not_found') throw error;
    return deviceRequest('/v1/device', marker, signal);
  }
  if (welcome.id !== hello.id || !welcome.result) throw new ApiError('failed');
  const version = welcome.result.protocol_version;
  if (!version || version.major !== PROTOCOL.major || !Number.isInteger(version.minor) ||
      version.minor < 0 || version.minor > 0xffffffff) throw new ApiError('unsupported_version');
  return welcome.result.device;
}

/** Forget this browser's cookie. Keep the origin proof if the server cannot confirm the request. */
export async function forgetDevice(marker, signal) {
  await deviceRequest('/v1/device/forget', marker, signal, {});
  device.clear(marker);
}

export async function pushRequest(marker, body, signal) {
  if (!sameDevice(marker, device.load())) throw new ApiError('device_changed');
  const state = await deviceRequest('/v1/push', marker, signal, body);
  if (!sameDevice(marker, device.load())) throw new ApiError('device_changed');
  if (typeof state?.enabled !== 'boolean' ||
      (state.key !== undefined && !/^[A-Za-z0-9_-]{87}$/.test(state.key)) ||
      (state.enabled && !/^[a-f0-9]{64}$/.test(state.fingerprint))) throw new ApiError('failed');
  return state;
}

async function deviceRequest(path, marker, signal, body, method) {
  const headers = { 'X-Navak-Device-Proof': marker.origin_proof };
  if (method) headers['X-Navak-Method'] = method;
  if (body) headers['content-type'] = 'application/json';
  const response = await fetch(path, {
    method: body ? 'POST' : 'GET', headers, body: body && JSON.stringify(body),
    credentials: 'same-origin', mode: 'same-origin', cache: 'no-store', redirect: 'error', signal,
  });
  signal?.throwIfAborted();
  if (!response.ok) {
    if (path.startsWith('/v1/permission/') || path.startsWith('/v1/outbox/')) {
      if (response.status === 409) throw new ApiError('pending_changed');
      if (response.status === 422) throw new ApiError('review_on_computer');
    }
    if (response.status === 409 && (method === 'phone.pending' || path === '/v1/reject')) throw new ApiError('pending_changed');
    const code = { 400: 'bad_request', 401: 'unauthorized', 403: 'forbidden', 404: 'not_found', 409: path === '/v1/push' ? 'push_changed' : path === '/v1/send' ? 'send_conflict' : method === 'queue.list' ? 'queue_changed' : method === 'sessions.list' ? 'list_changed' : 'history_unavailable', 413: 'too_large',
      422: path === '/v1/send' || method === 'sessions.transcript' ? 'chat_unsupported' : 'unsupported_version',
      429: 'rate_limited', 503: 'unavailable' }[response.status];
    throw new ApiError(code || 'failed');
  }
  if ((path === '/v1/send' || path === '/v1/reject' || path.startsWith('/v1/permission/') || path.startsWith('/v1/outbox/')) && response.status !== 200) throw new ApiError('unconfirmed');
  const value = await response.json();
  signal?.throwIfAborted();
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new ApiError('failed');
  return value;
}

export const sessionId = value => typeof value === 'string' && value.length === 36 &&
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(value);

async function grantedRequest(marker, path, body, signal, method) {
  function checkGrant() {
    signal.throwIfAborted();
    if (!sameDevice(marker, device.load())) throw new ApiError('device_changed');
  }
  checkGrant();
  try {
    return await deviceRequest(path, marker, signal, body, method);
  } finally {
    checkGrant();
  }
}

function readDevice(marker, method, body, signal) {
  return grantedRequest(marker, '/v1/read', body, signal, method);
}

export function canSend(marker) {
  return marker?.scopes?.includes('read') && marker.scopes.includes('send');
}

export function canReadPending(marker) {
  return marker?.scopes?.includes('approve') === true;
}

const validTicket = value => typeof value === 'string' && /^[A-Za-z0-9_-]{60}\.\d{13}\.[A-Za-z0-9_-]{43}$/.test(value);

function validAction(action) {
  return action && Object.keys(action).length === 3 && validTicket(action.ticket) &&
    typeof action.reference === 'string' && /^[A-Za-z0-9_-]{12}$/.test(action.reference) &&
    typeof action.label === 'string' && new TextEncoder().encode(action.label).length <= 96;
}

const validReference = reference => typeof reference === 'string' && /^[A-Za-z0-9_-]{12}$/.test(reference);
function permissionTicket(ticket, prefix) {
  return typeof ticket === 'string' && ticket.startsWith(prefix) && validTicket(ticket.slice(prefix.length));
}

async function permissionStep(marker, path, ticket, signal) {
  if (!canReadPending(marker)) throw new ApiError('forbidden');
  return grantedRequest(marker, '/v1/permission/' + path, { ticket }, signal);
}

/** Read exactly the request named by the row. No decision is made by this call. */
export async function reviewPermission(marker, action, signal) {
  if (!validTicket(action?.ticket) || !validReference(action.reference)) throw new ApiError('bad_request');
  const review = await permissionStep(marker, 'review', action.ticket, signal);
  if (Object.keys(review).length !== 5 || review.reference !== action.reference ||
      typeof review.tool !== 'string' || !review.tool || (action.label && review.tool !== action.label) ||
      /[\x00-\x1f\x7f]/.test(review.tool) || new TextEncoder().encode(review.tool).length > 96 ||
      typeof review.input !== 'string' || !review.input || new TextEncoder().encode(review.input).length > 65536 ||
      !['once', 'twice'].includes(review.confirmation) ||
      !permissionTicket(review.ticket, review.confirmation === 'twice' ? 'r1.' : 'a1.')) {
    throw new ApiError('unconfirmed');
  }
  // Formatting characters in the data must be visible JSON escapes on the review surface.
  if (/[\p{Bidi_Control}\u200b\u2060\ufeff]/u.test(review.tool + review.input)) throw new ApiError('unconfirmed');
  try { JSON.parse(review.input); } catch { throw new ApiError('unconfirmed'); }
  return review;
}

/** Obtain the final ticket for a second press, without answering the agent. */
export async function confirmPermission(marker, review, signal) {
  if (review?.confirmation !== 'twice' || !permissionTicket(review.ticket, 'r1.') ||
      !validReference(review.reference)) throw new ApiError('bad_request');
  const receipt = await permissionStep(marker, 'confirm', review.ticket, signal);
  if (Object.keys(receipt).length !== 2 || receipt.reference !== review.reference ||
      !permissionTicket(receipt.ticket, 'a1.')) throw new ApiError('unconfirmed');
  return receipt.ticket;
}

/** A single purpose-bound ticket is the entire decision. */
export async function allowPermissionOnce(marker, ticket, signal) {
  if (!permissionTicket(ticket, 'a1.')) throw new ApiError('bad_request');
  const receipt = await permissionStep(marker, 'allow-once', ticket, signal);
  if (receipt.allowed_once === true && Object.keys(receipt).length === 1) return;
  if (receipt.allowed_once === true && receipt.delivery === 'unconfirmed' &&
      Object.keys(receipt).length === 2) throw new ApiError('allowed_delivery_unconfirmed');
  throw new ApiError('unconfirmed');
}

function outgoingStep(marker, path, ticket, signal) {
  if (!canReadPending(marker)) throw new ApiError('forbidden');
  return grantedRequest(marker, '/v1/outbox/' + path, { ticket }, signal);
}

export async function reviewOutgoing(marker, action, signal) {
  if (!validAction(action)) throw new ApiError('bad_request');
  const card = await outgoingStep(marker, 'review', action.ticket, signal);
  const clear = text => typeof text === 'string' && text.trim() &&
    new TextEncoder().encode(text).length <= 16384 && !/[\p{Bidi_Control}\u0000-\u0009\u000b-\u001f\u007f-\u009f\u200b\u2060\ufeff]/u.test(text);
  if (Object.keys(card).length !== 5 || card.reference !== action.reference ||
      !clear(card.recipient) || !clear(card.body) || !Number.isSafeInteger(card.revision) ||
      card.revision < 0 || card.revision > 0xffffffff || !permissionTicket(card.ticket, 'or1.')) throw new ApiError('unconfirmed');
  return card;
}

export async function confirmOutgoing(marker, card, signal) {
  if (!validReference(card?.reference) || !permissionTicket(card.ticket, 'or1.')) throw new ApiError('bad_request');
  const receipt = await outgoingStep(marker, 'confirm', card.ticket, signal);
  if (Object.keys(receipt).length !== 2 || receipt.reference !== card.reference ||
      !permissionTicket(receipt.ticket, 'oa1.')) throw new ApiError('unconfirmed');
  return receipt.ticket;
}

export async function approveOutgoing(marker, ticket, signal) {
  if (!permissionTicket(ticket, 'oa1.')) throw new ApiError('bad_request');
  const receipt = await outgoingStep(marker, 'approve', ticket, signal);
  if (Object.keys(receipt).length !== 1 || receipt.approved !== true) throw new ApiError('unconfirmed');
}

export async function rejectPending(marker, ticket, signal) {
  if (!canReadPending(marker)) throw new ApiError('forbidden');
  if (!validTicket(ticket)) throw new ApiError('bad_request');
  const receipt = await grantedRequest(marker, '/v1/reject', { ticket }, signal);
  if (receipt.rejected === true && receipt.delivery === 'unconfirmed' && Object.keys(receipt).length === 2) throw new ApiError('denied_delivery_unconfirmed');
  if (receipt.rejected !== true || Object.keys(receipt).length !== 1) throw new ApiError('unconfirmed');
}

export async function readPending(marker, before, signal) {
  if (!canReadPending(marker)) throw new ApiError('forbidden');
  const page = await readDevice(marker, 'phone.pending', { before, limit: 20 }, signal);
  if (Object.keys(page).length !== 2 || !Array.isArray(page.items) || page.items.length > 20 ||
      !page.items.every(item => item && (Object.keys(item).length === 3 || (Object.keys(item).length === 4 && validAction(item.action))) &&
        ['permission', 'outbox'].includes(item.kind) && Number.isSafeInteger(item.at) &&
        typeof item.title === 'string' && new TextEncoder().encode(item.title).length <= 256) ||
      !(page.next_cursor === null || (page.items.length === 20 && typeof page.next_cursor === 'string' &&
        /^[A-Za-z0-9_-]{60}$/.test(page.next_cursor) && page.next_cursor !== before))) {
    throw new ApiError('failed');
  }
  return { items: page.items, next: page.next_cursor };
}

async function fingerprint(fields) {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(JSON.stringify(fields)));
  return Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2, '0')).join('');
}

/** An opaque tab-storage namespace changes even if a device's proof is replaced. */
export function draftScope(marker) {
  return fingerprint(['grant', marker.device_id, marker.origin_proof]);
}

export function attemptFingerprint(scope, session, operation, text) {
  return fingerprint(['phone-send', scope, session, operation, text]);
}

export async function sendDeviceText(marker, id, text, client_message_id, signal) {
  if (!canSend(marker)) throw new ApiError('forbidden');
  if (!sessionId(id) || !sessionId(client_message_id) || typeof text !== 'string' || !text.trim()) throw new ApiError('bad_request');
  const body = { id, text, client_message_id };
  if (new TextEncoder().encode(JSON.stringify(body)).length > 4096) throw new ApiError('too_large');
  const request = new AbortController();
  const cancel = () => request.abort();
  signal.throwIfAborted();
  signal.addEventListener('abort', cancel, { once: true });
  const timer = setTimeout(cancel, CALL_TIMEOUT_MS);
  try {
    const receipt = await grantedRequest(marker, '/v1/send', body, request.signal);
    if (receipt.accepted !== true || receipt.client_message_id !== client_message_id ||
        Object.keys(receipt).length !== 2) throw new ApiError('unconfirmed');
  } finally {
    clearTimeout(timer);
    signal.removeEventListener('abort', cancel);
  }
}

export async function readSessions(marker, offset, signal) {
  const { sessions, next_offset, list_cursor } = await readDevice(marker, 'sessions.list', { offset: offset ?? 0, limit: 50 }, signal);
  if (!Array.isArray(sessions) || sessions.length > 50 || !sessions.every(s => sessionId(s?.id) &&
      typeof s.title === 'string' && ['asleep', 'waking', 'active', 'idle', 'failed'].includes(s.state) &&
      Number.isSafeInteger(s.last_activity_at)) || !(next_offset === null ||
      (Number.isSafeInteger(next_offset) && next_offset > (offset ?? 0) && next_offset <= 0xffffffff))) throw new ApiError('failed');
  return { items: sessions, next: next_offset, cursor: validListCursor(list_cursor) ? list_cursor : null };
}

const validListCursor = cursor => typeof cursor === 'string' && /^[a-zA-Z0-9_-]{22}$/.test(cursor);

/** Each short subscription sends a ready comment and at most one fixed event. */
export async function waitForListChange(marker, cursor, signal) {
  const check = () => {
    signal.throwIfAborted();
    if (!sameDevice(marker, device.load())) throw new ApiError('device_changed');
  };
  check();
  if (!validListCursor(cursor)) throw new ApiError('failed');
  const reply = await fetch('/v1/list/events', { method: 'POST', mode: 'same-origin', credentials: 'same-origin',
    cache: 'no-store', redirect: 'error', signal, headers: {
      'Content-Type': 'application/json', Accept: 'text/event-stream', 'X-Navak-Device-Proof': marker.origin_proof,
    }, body: JSON.stringify({ cursor }) });
  check();
  if (!reply.ok) throw new ApiError(({ 401: 'unauthorized', 403: 'forbidden', 404: 'not_found',
    429: 'rate_limited' })[reply.status] || 'unavailable');
  if (reply.headers.get('content-type')?.split(';')[0] !== 'text/event-stream' || !reply.body) throw new ApiError('failed');
  const reader = reply.body.getReader();
  let input = '';
  let ready = false;
  let bytes = 0;
  const decoder = new TextDecoder('utf-8', { fatal: true });
  try {
    for (;;) {
      const { value, done } = await reader.read();
      check();
      if (done) {
        if (!ready || input || decoder.decode()) throw new ApiError('failed');
        return false;
      }
      bytes += value.byteLength;
      if (bytes > 128) throw new ApiError('failed');
      input += decoder.decode(value, { stream: true });
      let end;
      while ((end = input.indexOf('\n\n')) !== -1) {
        const event = input.slice(0, end);
        input = input.slice(end + 2);
        if (!ready && event === ': ready') ready = true;
        else if (ready && event === 'event: list.changed\ndata: {}') return true;
        else throw new ApiError('failed');
      }
    }
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

export async function readQueue(marker, id, signal) {
  if (!sessionId(id)) throw new ApiError('not_found');
  const { items, more } = await readDevice(marker, 'queue.list', { id }, signal);
  if (!Array.isArray(items) || items.length > 20 || typeof more !== 'boolean' ||
      (more && items.length !== 20) || !items.every(item => item &&
        ['sending', 'queued'].includes(item.status) && ['after_turn', 'steer'].includes(item.delivery) &&
        (item.text === null || (typeof item.text === 'string' && item.text.length <= 512 && new TextEncoder().encode(item.text).length <= 512)) &&
        Object.keys(item).every(key => ['text', 'delivery', 'status'].includes(key)))) throw new ApiError('failed');
  return { items, more };
}

export async function readToolResult(marker, id, signal) {
  if (!sessionId(id)) throw new ApiError('not_found');
  const data = await readDevice(marker, 'phone.tool_result', { id }, signal);
  if (!data || Object.keys(data).length !== 1 ||
      !(data.text === null || (typeof data.text === 'string' && new TextEncoder().encode(data.text).length <= 2048))) {
    throw new ApiError('failed');
  }
  return data.text;
}

export async function readTranscript(marker, id, before, signal) {
  if (!sessionId(id)) throw new ApiError('not_found');
  const { messages, next_cursor } = await readDevice(marker, 'sessions.transcript', { id, before, limit: 30 }, signal);
  if (!Array.isArray(messages) || messages.length > 30 || !messages.every(m =>
    ['user', 'assistant'].includes(m?.role) && typeof m.text === 'string') ||
    !(next_cursor === null || (typeof next_cursor === 'string' && next_cursor.length && next_cursor !== before))) throw new ApiError('failed');
  return { items: messages, next: next_cursor };
}

/** True with `?demo=1` (or any non-empty demo value other than 0). */
export function isDemo() {
  const v = new URLSearchParams(location.search).get('demo');
  return Boolean(v) && v !== '0';
}

/** Same input bytes as navak_remote::check_code, including both separators. */
export async function pairingDigits(code, publicKey) {
  const prefix = new TextEncoder().encode(`skiff-pair-check-v1\0${code}\0`);
  const bytes = new Uint8Array(prefix.length + publicKey.length);
  bytes.set(prefix);
  bytes.set(publicKey, prefix.length);
  const digest = new DataView(await crypto.subtle.digest('SHA-256', bytes));
  return String(digest.getUint16(0) % 100).padStart(2, '0');
}

export async function pair(code, deviceName, onCheck, signal, beforeFinish) {
  if (isDemo()) return demoPair(onCheck, signal);
  if (!/^[0-9a-f]{32}$/.test(code)) throw new ApiError('bad_code');
  const previousDevice = device.load();
  // Keep the private key non-extractable. Today's pairing uses only the public key.
  const keys = await crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, false, ['deriveBits']);
  const publicKey = new Uint8Array(await crypto.subtle.exportKey('raw', keys.publicKey));
  const keyHex = Array.from(publicKey, b => b.toString(16).padStart(2, '0')).join('');
  const digits = await pairingDigits(code, publicKey);
  signal?.throwIfAborted();
  const claim = await pairRequest('/v1/pair/claim', {
    body: { code, name: deviceName, key_hex: keyHex }, signal,
  });
  const { pairing_id, claim_secret, check_code, expires_at } = claim;
  if (typeof pairing_id !== 'string' || typeof claim_secret !== 'string' ||
      !/^[0-9a-f]{32}$/.test(pairing_id) || !/^[0-9a-f]{64}$/.test(claim_secret) ||
      check_code !== digits || !Number.isSafeInteger(expires_at)) throw new ApiError('bad_code');
  const deadline = Math.min(expires_at, Date.now() + 300000);
  if (deadline <= Date.now()) throw new ApiError('expired');
  onCheck(digits);
  while (Date.now() < deadline) {
    await sleep(Math.min(1500, deadline - Date.now()), signal);
    if (Date.now() >= deadline) break;
    const { state } = await pairRequest(`/v1/pair/status?id=${pairing_id}`, {
      headers: { 'X-Claim-Secret': claim_secret }, signal,
    });
    if (state === 'awaiting_confirmation') continue;
    if (state === 'refused') throw new ApiError('denied');
    if (state === 'expired' || Date.now() >= deadline) break;
    if (state === 'confirmed') {
      const current = device.load();
      if ((previousDevice || current) && !sameDevice(previousDevice, current)) throw new ApiError('device_changed');
      let oldDeliveryStopped = false;
      if (previousDevice) {
        // The old proof and cookie can revoke delivery only until finish replaces the cookie.
        try {
          await pushRequest(previousDevice, { op: 'remove' }, signal);
          oldDeliveryStopped = true;
        }
        catch (error) {
          if (!sameDevice(previousDevice, device.load())) throw new ApiError('device_changed');
          if (!['not_found', 'unauthorized', 'forbidden'].includes(error.code)) throw error;
          oldDeliveryStopped = error.code !== 'unauthorized';
        }
      }
      await beforeFinish?.(previousDevice, oldDeliveryStopped);
      signal?.throwIfAborted();
      const latest = device.load();
      if ((previousDevice || latest) && !sameDevice(previousDevice, latest)) throw new ApiError('device_changed');
      const { device_id, origin_proof } = await pairRequest('/v1/pair/finish', { body: { pairing_id, claim_secret }, signal });
      if (!hex128(device_id) || !hex128(origin_proof)) throw new ApiError('failed');
      return { device_id, origin_proof };
    }
    throw new ApiError('failed');
  }
  throw new ApiError('expired');
}

async function pairRequest(path, { body, headers, signal }) {
  const response = await fetch(path, {
    method: body ? 'POST' : 'GET',
    headers: body ? { 'content-type': 'application/json' } : headers,
    body: body && JSON.stringify(body),
    credentials: 'same-origin',
    mode: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
    signal,
  });
  signal?.throwIfAborted();
  if (!response.ok) {
    const code = { 404: 'bad_code', 410: 'expired', 429: 'rate_limited' }[response.status];
    throw new ApiError(code || 'failed');
  }
  const value = await response.json();
  signal?.throwIfAborted();
  if (!value || typeof value !== 'object') throw new ApiError('failed');
  return value;
}

function sleep(ms, signal) {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(new ApiError('aborted'));
      return;
    }
    const cancel = () => {
      clearTimeout(timer);
      reject(new ApiError('aborted'));
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', cancel);
      resolve();
    }, ms);
    signal?.addEventListener('abort', cancel, { once: true });
  });
}

/**
 * Connection to the engine with reconnect and heartbeat.
 * Emits: 'link' ({state, retryIn, reason}), 'open' (after every successful handshake), 'event' (engine event).
 * link states: connecting | online | reconnecting | offline | revoked | incompatible.
 */
export class DemoApi {
  constructor() {
    this.listeners = new Map();
    this.pending = new Map();
    this.nextId = 1;
    this.socket = null;
    this.state = 'connecting';
    this.attempt = 0;
    this.timer = null;
    this.heartbeat = null;
    this.stopped = true;
  }

  on(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, new Set());
    this.listeners.get(type).add(fn);
    return () => this.listeners.get(type).delete(fn);
  }

  emit(type, payload) {
    for (const fn of this.listeners.get(type) || []) {
      try {
        fn(payload);
      } catch (error) {
        console.error('listener failed', error);
      }
    }
  }

  setState(state, extra = {}) {
    this.state = state;
    this.emit('link', { state, retryIn: 0, ...extra });
  }

  /** Start the simulated connection loop. */
  start() {
    this.stopped = false;
    this.attempt = 0;
    this.connect();
    document.addEventListener('visibilitychange', this.onVisible);
    addEventListener('online', this.onVisible);
  }

  stop() {
    this.stopped = true;
    clearTimeout(this.timer);
    clearInterval(this.heartbeat);
    document.removeEventListener('visibilitychange', this.onVisible);
    removeEventListener('online', this.onVisible);
    this.dropSocket();
    this.failPending(new ApiError('link_lost'));
  }

  onVisible = () => {
    if (this.stopped || document.visibilityState === 'hidden') return;
    if (this.state !== 'online') this.retryNow();
    else this.ping(); // a phone wakes up with a dead socket more often than not
  };

  retryNow() {
    if (this.stopped || this.state === 'revoked' || this.state === 'incompatible') return;
    clearTimeout(this.timer);
    this.connect();
  }

  connect() {
    this.dropSocket();
    this.setState(this.attempt === 0 ? 'connecting' : 'reconnecting');
    const socket = new DemoSocket();
    this.socket = socket;
    socket.onopen = () => this.handshake(socket);
    socket.onmessage = (message) => this.onFrame(message.data);
    socket.onerror = () => {};
    socket.onclose = (closeEvent) => {
      if (this.socket !== socket) return;
      this.socket = null;
      this.onClosed(closeEvent && closeEvent.code);
    };
  }

  dropSocket() {
    const socket = this.socket;
    this.socket = null;
    if (socket) {
      socket.onclose = null;
      try {
        socket.close();
      } catch {
        /* already closed */
      }
    }
  }

  async handshake(socket) {
    try {
      const welcome = await this.call('hello', {
        protocol_version: PROTOCOL,
        client_name: 'navak-phone',
        client_version: CLIENT_VERSION,
      }, { timeout: 10000 });
      if (this.socket !== socket) return;
      this.engineVersion = welcome && welcome.engine_version;
      this.attempt = 0;
      this.setState('online');
      this.startHeartbeat();
      this.emit('open', welcome);
    } catch (error) {
      if (this.socket !== socket) return;
      if (error.code === 'unsupported_version') {
        this.stopped = true;
        this.dropSocket();
        this.setState('incompatible');
      } else if (error.code === 'unauthorized' || error.code === 'unauthenticated') {
        this.revoke();
      } else {
        this.dropSocket();
        this.onClosed(0);
      }
    }
  }

  revoke() {
    this.stopped = true;
    clearInterval(this.heartbeat);
    this.dropSocket();
    this.failPending(new ApiError('link_lost'));
    this.setState('revoked');
  }

  onClosed(code) {
    clearInterval(this.heartbeat);
    this.failPending(new ApiError('link_lost'));
    if (this.stopped) return;
    if (code === 4401) return this.revoke();
    const delay = BACKOFF_MS[Math.min(this.attempt, BACKOFF_MS.length - 1)];
    this.attempt += 1;
    const jittered = Math.round(delay * (0.8 + Math.random() * 0.4));
    if (navigator.onLine === false) this.setState('offline', { retryIn: Math.ceil(jittered / 1000) });
    else this.setState('reconnecting', { retryIn: Math.ceil(jittered / 1000) });
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.connect(), jittered);
  }

  startHeartbeat() {
    clearInterval(this.heartbeat);
    this.heartbeat = setInterval(() => this.ping(), HEARTBEAT_MS);
  }

  async ping() {
    try {
      await this.call('engine.status', undefined, { timeout: 8000 });
    } catch (error) {
      if (error.code === 'timeout' && this.socket && !this.stopped) {
        // Half-open socket: drop it and let the backoff loop reconnect.
        const dead = this.socket;
        this.socket = null;
        dead.onclose = null;
        try { dead.close(); } catch { /* ignore */ }
        this.onClosed(0);
      }
    }
  }

  onFrame(data) {
    let message;
    try {
      message = JSON.parse(data);
    } catch {
      return; // not ours to crash on
    }
    if (message && typeof message === 'object' && 'event' in message) {
      this.emit('event', { event: String(message.event), data: message.data || {} });
      return;
    }
    const waiting = this.pending.get(message.id);
    if (!waiting) return;
    this.pending.delete(message.id);
    clearTimeout(waiting.timer);
    if (message.error) waiting.reject(new ApiError(message.error.code || 'internal', message.error.message));
    else waiting.resolve(message.result);
  }

  failPending(error) {
    for (const [, waiting] of this.pending) {
      clearTimeout(waiting.timer);
      waiting.reject(error);
    }
    this.pending.clear();
  }

  /** Call a method; resolves with `result` or rejects with ApiError. */
  call(method, params, { timeout = CALL_TIMEOUT_MS } = {}) {
    const socket = this.socket;
    if (!socket || socket.readyState !== 1) return Promise.reject(new ApiError('link_lost'));
    const id = this.nextId++;
    const frame = params === undefined ? { id, method } : { id, method, params };
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new ApiError('timeout'));
      }, timeout);
      this.pending.set(id, { resolve, reject, timer });
      try {
        socket.send(JSON.stringify(frame));
      } catch {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(new ApiError('link_lost'));
      }
    });
  }
}

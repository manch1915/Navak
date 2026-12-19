// Entry point: routing between the screens, link state bar, boot.
//
// Routes (hash based so the server only has to serve index.html):  #/  list,  #/s/<id>  chat.
// The pairing code arrives as `/pair#c=<code>`; it is read once and removed from the address bar
// before anything else happens, so it never stays in history or in a screenshot of the URL.

import { approveOutgoing, confirmOutgoing, reviewOutgoing, allowPermissionOnce, confirmPermission, reviewPermission, DemoApi, canSend, canReadPending, device, draftScope, forgetDevice, isDemo, readPending, rejectPending, readQueue, readToolResult, readSessions, readTranscript,
  restoreDevice, sameDevice, sendDeviceText, sessionId, waitForListChange } from './api.js';
import { PhoneDrafts, ReadPage, Store } from './model.js';
import { h } from './dom.js';
import { t } from './i18n.js';
import { createList, createPending } from './views/list.js';
import { createChat, createReadChat } from './views/chat.js';
import { createPair } from './views/pair.js';
import { createNotices, forgetNotices } from './notices.js';

document.title = t('app.title');

const demo = isDemo();
const linkbar = document.getElementById('linkbar');
const view = document.getElementById('view');
const api = demo ? new DemoApi() : null;
const store = demo ? new Store(api) : null;
let list = null;
let drafts = null;

// A QR always starts a new pairing, including while a saved device is being checked.
function takePairCode() {
  const fragment = location.hash.startsWith('#c=');
  if (!fragment && location.pathname !== '/pair') return undefined;
  const match = /^#c=([A-Za-z0-9_-]{8,200})$/.exec(location.hash);
  history.replaceState(null, '', `/${location.search}`);
  return match?.[1] || null;
}

let current = null;
let currentKey = '';
let active = null;
let request = null;

const nav = {
  go(path) {
    location.hash = `#${path}`;
  },
  async forget() {
    if (!active || request) return;
    const marker = active;
    const mine = new AbortController();
    request = mine;
    try {
      if (!demo) await forgetNotices(marker, mine.signal);
      if (request !== mine || active !== marker || (!demo && !sameDevice(marker, device.load()))) return;
      await forgetDevice(marker, mine.signal);
      if (request === mine) {
        if (location.hash.startsWith('#c=') || device.load()) boot();
        else startPairing();
      }
    } finally {
      if (request === mine) request = null;
    }
  },
};

function show(next, key = '') {
  if (current) current.destroy();
  current = next;
  currentKey = key;
  view.replaceChildren(next ? next.el : '');
}

function route() {
  if (!active) return;
  const match = /^#\/s\/(.+)$/.exec(location.hash);
  if (!demo && canReadPending(active) && location.hash === '#/pending') {
    if (currentKey === 'pending') return;
    const marker = active;
    const page = new ReadPage((before, signal) => readPending(marker, before, signal),
      (_, next) => next, code => {
        if (code === 'forbidden' && active === marker) boot();
        else readAccessError(marker, code);
      });
    show(createPending(nav, page, (ticket, signal) => rejectPending(marker, ticket, signal), {
      review: (action, signal) => reviewPermission(marker, action, signal),
      confirm: (result, signal) => confirmPermission(marker, result, signal),
      allow: (ticket, signal) => allowPermissionOnce(marker, ticket, signal),
    }, {
      review: (action, signal) => reviewOutgoing(marker, action, signal),
      confirm: (card, signal) => confirmOutgoing(marker, card, signal),
      allow: (ticket, signal) => approveOutgoing(marker, ticket, signal),
    }), 'pending');
  } else if (match && (demo || sessionId(match[1]))) {
    const id = match[1];
    if (currentKey === `chat:${id}`) return;
    const marker = active;
    const next = demo ? createChat(store, id, nav) : createReadChat(
      new ReadPage((cursor, signal) => readTranscript(marker, id, cursor, signal),
        (current, older) => [...older, ...current], code => readAccessError(marker, code)),
      id, list.items.find(session => session.id === id), nav, signal => readQueue(marker, id, signal), drafts, signal => readToolResult(marker, id, signal));
    show(next, `chat:${id}`);
  } else if (currentKey !== 'list') {
    const marker = active;
    const returning = currentKey === 'pending';
    const approvalsOnly = canReadPending(marker) && !marker.scopes.includes('read');
    show(createList(store, nav, { demo, page: approvalsOnly ? null : list, pending: !demo && canReadPending(marker),
      notices: demo || approvalsOnly ? null : createNotices(marker),
      watch: (cursor, signal) => waitForListChange(marker, cursor, signal) }), 'list');
    if (returning) view.querySelector('[data-pending]')?.focus();
  }
}

function disconnect() {
  request?.abort();
  request = null;
  active = null;
  drafts?.close();
  drafts = null;
  api?.stop();
  store?.reset();
  list?.cancel();
  list = null;
  linkbar.hidden = true;
}

function startPairing(initialCode = null, notice = '') {
  disconnect();
  if (!demo) PhoneDrafts.forget();
  if (location.hash) history.replaceState(null, '', `/${location.search}`);
  show(createPair({ initialCode, notice, onDone: boot }), 'pair');
}

function begin(marker, scope) {
  active = marker;
  if (scope) drafts = new PhoneDrafts(scope,
    (id, text, key, signal) => sendDeviceText(marker, id, text, key, signal),
    (id, code) => {
      if (active !== marker) return;
      if (code === 'not_found') {
        if (currentKey === `chat:${id}`) current.missing();
      } else if (code === 'forbidden') {
        PhoneDrafts.forget();
        boot();
      } else readAccessError(marker, code);
    });
  else if (!demo) PhoneDrafts.forget();
  if (demo) api.start();
  else list = new ReadPage((offset, signal) => readSessions(marker, offset, signal),
    (current, more) => Array.from(new Map([...current, ...more].map(s => [s.id, s])).values()),
    code => readAccessError(marker, code));
  route();
}

function readAccessError(marker, code) {
  if (active !== marker) return;
  if (code === 'forbidden') {
    list.clear();
    drafts?.close();
    drafts = null;
    PhoneDrafts.forget();
    return;
  }
  if (location.hash.startsWith('#c=') || code === 'device_changed') {
    PhoneDrafts.forget();
    boot();
    return;
  }
  device.clear(marker);
  if (device.load()) boot();
  else startPairing(null, t('link.auth_lost'));
}

function checkView(error) {
  const el = h('div', { class: 'pair' });
  if (!error) {
    el.append(h('p', { role: 'status', text: t('common.loading') }));
  } else if (error.code === 'unsupported_version') {
    el.append(
      h('p', { role: 'alert', text: t('link.version_mismatch') }),
      h('button', { class: 'btn', type: 'button', text: t('common.refresh'), onclick: () => location.reload() }),
    );
  } else {
    el.append(
      h('p', { role: 'alert', text: t(error.code === 'rate_limited' ? 'pair.rate_limited' : 'link.check_failed') }),
      h('button', { class: 'btn', type: 'button', text: t('common.retry'), onclick: boot }),
      h('button', { class: 'btn', type: 'button', text: t('link.pair_again'), onclick: () => startPairing() }),
    );
  }
  return { el, update() {}, destroy() {} };
}

async function boot() {
  const fresh = takePairCode();
  if (fresh !== undefined) {
    if (!demo) device.load(); // remove obsolete full-token storage even on a QR visit
    startPairing(fresh);
    return;
  }
  disconnect();
  if (demo) { begin({ demo: true }); return; }
  const mine = new AbortController();
  request = mine;
  show(checkView(), 'checking');
  try {
    const marker = await restoreDevice(mine.signal);
    const scope = canSend(marker) ? await draftScope(marker) : null;
    if (request !== mine) return;
    if (location.hash.startsWith('#c=')) { boot(); return; }
    request = null;
    if (marker) begin(marker, scope);
    else startPairing();
  } catch (error) {
    if (request !== mine) return;
    if (location.hash.startsWith('#c=')) { boot(); return; }
    request = null;
    if (error.code === 'unauthorized') startPairing(null, t('link.auth_lost'));
    else show(checkView(error), 'check-error');
  }
}


// 2. Link state bar.
api?.on('link', ({ state, retryIn }) => {
  if (!active) return;
  if (state === 'revoked') {
    startPairing(null, t('link.revoked'));
    return;
  }
  if (state === 'online') {
    linkbar.hidden = true;
    linkbar.className = '';
    return;
  }
  linkbar.hidden = false;
  linkbar.className = state === 'connecting' ? '' : 'bad';
  const text = {
    connecting: t('link.connecting'),
    reconnecting: t('link.reconnecting', { n: retryIn }),
    offline: t('link.offline'),

    incompatible: t('link.version_bad'),
  }[state] || '';
  const kids = [h('span', { class: 'grow' }, text)];
  if (state === 'reconnecting' || state === 'offline') {
    kids.push(h('button', { type: 'button', text: t('link.retry_now'), onclick: () => api.retryNow() }));
  }

  linkbar.replaceChildren(...kids);
});

// 3. Views redraw when the store changes.
store?.subscribe(() => {
  if (current) current.update();
});

// A relative "5 min" age goes stale while the screen stays open.
setInterval(() => {
  if (current && currentKey === 'list' && document.visibilityState === 'visible') current.update();
}, 30000);

addEventListener('hashchange', () => {
  if (location.hash.startsWith('#c=')) boot();
  else route();
});

addEventListener('storage', event => {
  if (!demo && currentKey !== 'pair' && (event.key === 'navak.device' || event.key === null)) {
    if (sameDevice(active, device.load())) return;
    PhoneDrafts.forget();
    boot();
  }
});

boot();

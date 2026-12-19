// Tiny element builder. Everything the engine sends goes in through
// textContent / text nodes, never through markup: there is deliberately no
// innerHTML anywhere in this page.

import { t } from './i18n.js';

// Static paths only. Inline SVG inherits the theme without a request or an inline style.
const paths = {
  bell: 'M5 17h14l-2-3V9a5 5 0 0 0-10 0v5l-2 3Zm5 3a2 2 0 0 0 4 0',
  bellOff: 'm3 3 18 18m-4-8V9a5 5 0 0 0-7-4.6M7 9v5l-2 3h12m-7 3a2 2 0 0 0 4 0',
  back: 'M15 5l-7 7 7 7',
  logout: 'M10 4H5v16h5m4-12 4 4-4 4m-6-4h10',
  refresh: 'M20 5v5h-5m5 0a8 8 0 1 0 .2 4',
  down: 'M12 4v16m-6-6 6 6 6-6',
  up: 'M12 20V4m-6 6 6-6 6 6',
  close: 'm6 6 12 12M18 6 6 18',
  chevron: 'm9 5 7 7-7 7',
  active: 'M2 12h5l3-8 4 16 3-8h5',
  asleep: 'M20 14a8.5 8.5 0 0 1-10-11A9 9 0 1 0 20 14Z',
  ready: 'm5 12 4 4 10-10',
  clock: 'M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0Zm-9-5v5l3 2',
};

export function icon(name) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('class', 'icon');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  const path = document.createElementNS(ns, 'path');
  path.setAttribute('d', paths[name]);
  svg.append(path);
  return svg;
}

export function iconButton(name, label, props) {
  return h('button', { type: 'button', 'aria-label': label, title: label, ...props }, icon(name));
}

/** Shared controls for reading a list or a transcript page, including an explicit retry. */
export function readControls(page, update, moreLabel) {
  const refresh = iconButton('refresh', t('common.refresh'), { class: 'iconbtn', onclick: () => page.load(update) });
  const more = h('button', { class: 'more', type: 'button', text: t(moreLabel), onclick: () => page.load(update, true) });
  const message = h('span', { role: 'status' });
  const retry = h('button', { class: 'btn', type: 'button', text: t('common.retry'),
    onclick: () => page.load(update, page.retryMore) });
  const notice = h('div', { class: 'read-notice' }, message, retry);
  const reasons = { forbidden: 'read.forbidden', rate_limited: 'pair.rate_limited', unavailable: 'read.unavailable',
    history_unavailable: 'read.history_unavailable', chat_unsupported: 'send.chat_unsupported', not_found: 'chat.not_found',
    pending_changed: 'pending.changed' };
  function sync() {
    refresh.disabled = more.disabled = Boolean(page.request);
    more.hidden = page.next === null || Boolean(page.error);
    notice.hidden = !page.request && !page.error;
    retry.hidden = !page.error || page.error === 'chat_unsupported';
    message.textContent = page.error ? t(reasons[page.error] || 'read.failed') : page.request ? t('common.loading') : '';
  }
  return { refresh, more, notice, sync };
}

/** Attention and errors keep their words, even in compact rows. */
export function sessionState(session, compact = false) {
  const reason = session.attention?.reason;
  const known = ['permission', 'question', 'turn_finished', 'failed'];
  const label = session.attention
    ? t(`attn.${known.includes(reason) ? reason : 'other'}`)
    : t(`state.${session.state}`);
  let cls = 'idle';
  let mark = 'ready';
  if (reason === 'failed' || (!session.attention && session.state === 'failed')) {
    cls = 'failed';
    mark = null;
  } else if (session.attention) {
    if (reason !== 'turn_finished') {
      cls = 'attn';
      mark = null;
    }
  } else if (session.state === 'active' || session.state === 'waking') {
    cls = 'working';
    mark = 'active';
  } else if (session.state === 'asleep') {
    cls = 'asleep';
    mark = 'asleep';
  }
  return h('span', { class: `state ${cls}`, title: label },
    mark ? icon(mark) : null,
    h('span', { class: compact && mark ? 'compact-label' : '' }, label));
}

/**
 * @param {string} tag
 * @param {Record<string, any> | null} [props]  class, text, on<event> handlers, other keys become attributes
 * @param {...any} kids  Nodes, strings (as text) or arrays of them
 * @returns {HTMLElement}
 */
export function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  if (props) {
    for (const [key, value] of Object.entries(props)) {
      if (value === undefined || value === null || value === false) continue;
      if (key === 'class') el.className = value;
      else if (key === 'text') el.textContent = String(value);
      else if (key.startsWith('on')) {
        // Only real functions; a string here would become an inline handler attribute.
        if (typeof value === 'function') el.addEventListener(key.slice(2), value);
      } else el.setAttribute(key, value === true ? '' : String(value));
    }
  }
  append(el, kids);
  return el;
}

/** Append nodes or text (strings are text nodes, never parsed). */
export function append(el, kids) {
  for (const kid of kids.flat(Infinity)) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
}

/** Replace the children of `el`. */
export function fill(el, ...kids) {
  el.replaceChildren();
  append(el, kids);
}

/** Two-letter badge for a project name. */
export function initials(name) {
  const parts = String(name || '?').trim().split(/[\s_\-./\\]+/).filter(Boolean);
  const letters = parts.length > 1 ? parts[0][0] + parts[1][0] : (parts[0] || '?').slice(0, 2);
  return letters.toUpperCase();
}

/** Stable colour class index 0..5 for a string. */
export function colorIndex(text) {
  let hash = 0;
  for (const ch of String(text)) hash = (hash * 31 + ch.codePointAt(0)) >>> 0;
  return hash % 6;
}

/** A random id for idempotency keys (operation ids, client message ids). */
export function uuid() {
  if (globalThis.crypto && typeof crypto.randomUUID === 'function') return crypto.randomUUID();
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  bytes[6] = (bytes[6] & 15) | 64;
  bytes[8] = (bytes[8] & 63) | 128;
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join('-');
}

/** Cut text to `max` UTF-16 units for display, marking the cut. */
export function clip(text, max) {
  const s = String(text ?? '');
  return s.length > max ? s.slice(0, max) + '…' : s;
}

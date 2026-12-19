// Session list: "Need attention", "Working", then everything else; approvals pinned on top.

import { h, iconButton, initials, colorIndex, sessionState, readControls } from '../dom.js';
import { t, ago, readSessionTitle } from '../i18n.js';
import { pendingCard } from './cards.js';
import { permissionDialog } from './permission.js';
import { followList } from '../list-live.js';

const OTHER_PAGE = 20;
let keyboardReturn = null;

export function createPending(nav, page, reject, permissions, outgoing) {
  const heading = h('h1', { text: t('list.confirmations'), tabindex: '-1' });
  const back = iconButton('back', t('chat.back'), { class: 'iconbtn', onclick: () => nav.go('/') });
  const controls = readControls(page, update, 'pending.next');
  const body = h('div');
  const status = h('p', { role: 'status', hidden: true });
  let submission;
  let confirmation;
  function setStatus(key) {
    status.hidden = !key;
    status.textContent = key ? t(key) : '';
  }
  function canDecide(item) {
    return !submission && !page.request && !document.hidden && page.items.includes(item);
  }
  function closeConfirmation() {
    if (!confirmation) return;
    const { dialog, reader } = confirmation;
    confirmation = null;
    reader?.abort();
    dialog.close();
    dialog.remove();
  }
  function ask(item, description) {
    if (confirmation || !canDecide(item)) return;
    const cancel = h('button', { class: 'btn', type: 'button', autofocus: true,
      text: t('common.cancel'), onclick: closeConfirmation });
    const deny = h('button', { class: 'btn', type: 'button', text: t('req.deny'), onclick: () => {
      if (confirmation?.dialog !== dialog) return;
      closeConfirmation();
      decide(item, signal => reject(item.action.ticket, signal), 'pending.rejected');
    } });
    const dialog = h('dialog', { class: 'pending-confirm', 'aria-labelledby': 'pending-confirm-title',
      'aria-describedby': 'pending-confirm-card', oncancel: event => {
        event.preventDefault();
        closeConfirmation();
      } },
      h('h2', { id: 'pending-confirm-title', text: t(item.kind === 'outbox' ? 'pending.deny_outgoing' : 'pending.deny_confirm') }),
      h('p', { id: 'pending-confirm-card', text: description }),
      h('div', { class: 'actions' }, cancel, deny));
    confirmation = { item, dialog };
    el.append(dialog);
    dialog.showModal();
  }
  function inspect(item) {
    if (confirmation || !canDecide(item)) return;
    const reader = new AbortController();
    const api = item.kind === 'outbox' ? outgoing : permissions;
    const dialog = permissionDialog(item, api, reader.signal, closeConfirmation, ticket => {
      if (confirmation?.dialog !== dialog || !canDecide(item)) return;
      closeConfirmation();
      decide(item, signal => api.allow(ticket, signal), item.kind === 'outbox' ? 'out.approved' : 'pending.allowed');
    }, code => page.onAccessError(code));
    confirmation = { item, dialog, reader };
    el.append(dialog);
    dialog.showModal();
  }
  async function decide(item, send, resultKey) {
    if (!canDecide(item)) return;
    const mine = new AbortController();
    submission = mine;
    heading.focus();
    setStatus(null);
    update();
    try {
      await send(mine.signal);
      if (!mine.signal.aborted) setStatus(resultKey);
    } catch (error) {
      if (mine.signal.aborted) return;
      if (['unauthorized', 'forbidden', 'device_changed'].includes(error.code)) {
        page.onAccessError(error.code);
        return;
      }
      setStatus(({ pending_changed: 'pending.card_changed', denied_delivery_unconfirmed: 'pending.delivery',
        allowed_delivery_unconfirmed: 'pending.allow_delivery' })[error.code] || 'pending.unconfirmed');
    } finally {
      if (submission === mine) {
        submission = null;
        page.clear();
        page.load(update);
      }
    }
  }
  function row(item) {
    const kind = t(item.kind === 'permission' ? 'attn.permission' : 'out.title');
    const description = [item.title, item.action?.label, item.action?.reference].filter(Boolean).join(' · ');
    return h('li', { class: 'card' }, h('strong', { text: kind }),
      item.title ? h('div', { text: item.title }) : null,
      item.action ? h('div', { text: [item.action.label, item.action.reference].filter(Boolean).join(' · ') }) : null,
      h('div', { class: 'pending-footer' }, h('span', { class: 'meta', text: ago(item.at) }),
      item.action && (item.kind === 'outbox' ? outgoing : permissions) ? iconButton('chevron',
        [t(item.kind === 'outbox' ? 'out.review' : 'req.review'), description].filter(Boolean).join(' · '),
        { class: 'iconbtn', disabled: Boolean(submission), onclick: () => inspect(item) }) : null,
      item.action ? h('button', { class: 'btn', type: 'button', disabled: Boolean(submission),
        'aria-label': [t('req.deny'), kind, description].join(' · '), text: t('req.deny'),
        onclick: () => ask(item, description) }) : null));
  }
  const el = h('div', { class: 'view' },
    h('header', { class: 'top' }, back, heading, controls.refresh),
    controls.notice, status, h('div', { class: 'scroll' }, body, controls.more));
  function update() {
    if (confirmation && !canDecide(confirmation.item)) closeConfirmation();
    // Move focus before disabling or hiding the button that started this read.
    if (page.request && (controls.more === document.activeElement ||
        controls.refresh === document.activeElement || controls.notice.contains(document.activeElement))) {
      heading.focus();
    }
    controls.sync();
    if (submission) {
      controls.refresh.disabled = true;
      controls.more.disabled = true;
    }
    const rows = page.error || page.request ? [] : page.items.map(row);
    body.replaceChildren(...(rows.length ? [h('ul', { class: 'pending-list' }, rows)] :
      page.loaded && !page.error && !page.request ? [h('p', { class: 'empty', text: t('pending.empty') })] : []));
  }
  function visibility() {
    closeConfirmation();
    submission?.abort();
    submission = null;
    setStatus(null);
    page.cancel();
    page.clear();
    if (document.hidden) update();
    else page.load(update);
  }
  document.addEventListener('visibilitychange', visibility);
  visibility();
  queueMicrotask(() => { if (heading.isConnected) heading.focus(); });
  return { el, update, destroy() {
    closeConfirmation();
    submission?.abort();
    submission = null;
    document.removeEventListener('visibilitychange', visibility);
    page.cancel();
    page.clear();
  } };
}

export function createList(store, nav, { demo, page, watch, notices, pending }) {
  let shown = OTHER_PAGE;

  const title = h('h1', { text: t('list.title') });
  const failure = h('div', { class: 'err', role: 'alert', hidden: true });
  const forget = iconButton('logout', t('list.forget'), {
    class: 'iconbtn',
    onclick: async () => {
      if (forget.disabled || !confirm(t('list.forget_confirm'))) return;
      forget.disabled = true;
      failure.hidden = true;
      try {
        await nav.forget();
      } catch (error) {
        failure.textContent = t(error.code === 'rate_limited' ? 'pair.rate_limited' : 'list.forget_failed');
        failure.hidden = false;
      } finally {
        forget.disabled = false;
        if (!failure.hidden) forget.focus();
      }
    },
  });
  const controls = page && readControls(page, update, 'list.next');
  const changes = page && h('span', { class: 'sr-only', role: 'status' });
  const body = h('div');
  const scroll = h('div', { class: 'scroll' }, body, controls?.more);
  const el = h('div', { class: 'view' },
    h('header', { class: 'top list-top' }, title, controls?.refresh, notices?.button, demo ? null : forget),
    pending ? h('button', { class: 'btn', type: 'button', 'data-pending': '', text: t('list.confirmations'),
      onclick: () => nav.go('/pending') }) : null,
    failure, changes, notices?.notice, controls?.notice, scroll);
  const canReplace = () => scroll.scrollTop === 0 && !el.contains(document.activeElement);
  const live = page && watch && followList(page, watch, canReplace, changed => {
    const label = t(changed ? 'list.changed' : 'common.refresh');
    controls.refresh.setAttribute('aria-label', label);
    controls.refresh.title = label;
    controls.refresh.toggleAttribute('data-updated', changed);
    changes.textContent = changed ? label : '';
  }, update);
  scroll.addEventListener('scroll', () => live?.sync(), { passive: true });
  el.addEventListener('focusout', () => queueMicrotask(() => live?.sync()));

  function row(session) {
    const project = demo ? store.projectName(session) : '';
    return h('button', {
      class: demo ? 'row' : 'row read-row', type: 'button', 'data-session': session.id,
      onclick: (event) => {
        keyboardReturn = event.detail === 0 ? session.id : null;
        nav.go(`/s/${encodeURIComponent(session.id)}`);
      },
    },
      demo ? h('span', { class: `badge pc${colorIndex(session.project_id)}`, 'aria-hidden': 'true' }, initials(project)) : null,
      h('span', { class: 'main' },
        h('span', { class: 'row-meta' },
          demo ? h('span', { class: 'proj' }, project) : null,
          sessionState(session, demo),
          h('span', { class: 'time' }, ago(session.last_activity_at))),
        h('span', { class: 'title' }, demo ? session.title : readSessionTitle(session.id, session.title)),
        demo && session.preview ? h('span', { class: 'prev' }, session.preview) : null));
  }

  function group(label, count, rows, cls) {
    if (!count) return null;
    return [h('h2', { class: `group-h ${cls || ''}` }, h('span', null, label), h('span', { class: 'n' }, String(count))), rows];
  }

  function demoRows() {
    const g = store.groups();
    const cards = store.pendingCards();
    const rows = [];
    if (cards.length) {
      rows.push(h('h2', { class: 'group-h attn' }, h('span', null, t('list.confirmations')), h('span', { class: 'n' }, String(cards.length))));
      for (const card of cards) rows.push(pendingCard(store, card, { onOpen: (id) => nav.go(`/s/${encodeURIComponent(id)}`) }));
    }
    rows.push(group(t('list.attention'), g.attention.length, g.attention.map(row), 'attn'));
    rows.push(group(t('list.working'), g.working.length, g.working.map(row)));
    const visibleOther = g.other.slice(0, shown);
    rows.push(group(t('list.other'), g.other.length, [
      visibleOther.map(row),
      g.other.length > shown
        ? h('button', { class: 'more', type: 'button', onclick: () => { shown += OTHER_PAGE; update(); } },
          t('list.more', { n: g.other.length - shown }))
        : null,
    ]));
    if (store.listReady && !store.sessions.size && !cards.length) {
      rows.push(h('div', { class: 'empty' }, h('b', null, t('list.empty_title')), t('list.empty_hint')));
    } else if (!store.listReady) {
      rows.push(h('div', { class: 'empty' }, t('common.loading')));
    }
    return rows;
  }

  function update() {
    controls?.sync();
    const rows = demo ? demoRows() : (page?.items ?? []).map(row);
    if (page?.loaded && !page.error && !rows.length) {
      rows.push(h('div', { class: 'empty' }, h('b', null, t('list.empty_title')), t('list.empty_hint')));
    }
    const focused = document.activeElement?.dataset.session;
    body.replaceChildren(...rows.flat(Infinity).filter(Boolean));
    if (focused) body.querySelector(`[data-session="${CSS.escape(focused)}"]`)?.focus({ preventScroll: true });
    live?.sync();
  }

  update();
  if (page && !page.loaded && !page.error) page.load(update);
  if (keyboardReturn) {
    const id = keyboardReturn;
    keyboardReturn = null;
    requestAnimationFrame(() => body.querySelector(`[data-session="${CSS.escape(id)}"]`)?.focus());
  }
  return { el, update, destroy() { live?.stop(); page?.cancel(); notices?.close(); } };
}

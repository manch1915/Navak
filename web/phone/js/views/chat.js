// One session: feed, pending approvals of this session, queued messages, composer.

import { h, clip, icon, iconButton, sessionState, readControls } from '../dom.js';
import { t, language, duration, errorText, readSessionTitle } from '../i18n.js';
import { pendingCard } from './cards.js';
import { followReply, transcriptTail } from '../list-live.js';

const DRAFT_PREFIX = 'navak.draft.';
// A send can outlive its view when the user switches sessions.
const pendingSends = new Map();

function readDraft(id) {
  try {
    return sessionStorage.getItem(DRAFT_PREFIX + id) || '';
  } catch {
    return '';
  }
}
function writeDraft(id, text) {
  try {
    if (text) sessionStorage.setItem(DRAFT_PREFIX + id, text);
    else sessionStorage.removeItem(DRAFT_PREFIX + id);
  } catch {
    /* storage unavailable: the draft just does not survive a reload */
  }
}

function clock(ts) {
  if (!ts) return '';
  return new Intl.DateTimeFormat(language(), { hour: '2-digit', minute: '2-digit' }).format(new Date(ts));
}

function messageBubble(role, text, live = false) {
  const user = role === 'user';
  return h('article', {
    class: (user ? 'msg-user' : 'msg-agent') + (live ? ' live' : ''),
    'aria-label': t(user ? 'chat.from_user' : 'chat.from_assistant'),
  }, text);
}

/** What a tool call is about, as one short line. */
function toolArg(input) {
  if (!input || typeof input !== 'object') return '';
  const pick = input.command ?? input.file_path ?? input.path ?? input.pattern ?? input.url ?? input.query ?? '';
  return clip(Array.isArray(pick) ? pick.join(' ') : String(pick), 160);
}

function chatHeader(nav, action) {
  const stateSub = h('span', { class: 'sub' });
  const title = h('h1');
  const back = iconButton('back', t('chat.back'), { class: 'iconbtn', onclick: () => nav.go('/') });
  if (document.activeElement?.matches('button:focus-visible')) {
    requestAnimationFrame(() => { if (back.isConnected) back.focus({ preventScroll: true }); });
  }
  return {
    el: h('header', { class: 'top chat-top' }, back, h('div', { class: 'chat-heading' }, title, stateSub), action),
    update(session, name = session?.title || t('chat.title')) {
      title.textContent = name;
      stateSub.replaceChildren(...(session ? [sessionState(session)] : []));
    },
  };
}

function queuePanel(read, accessError) {
  const heading = h('h2', { id: 'read-queue-title', text: t('chat.queue_title') });
  const message = h('p', { role: 'status' });
  const rows = h('ol');
  const retry = h('button', { class: 'btn', type: 'button', hidden: true, text: t('common.retry'), onclick: () => {
    toggle.focus({ preventScroll: true });
    load();
  } });
  const panel = h('section', { id: 'read-queue', class: 'read-queue', hidden: true,
    'aria-labelledby': heading.id, tabindex: '0' }, heading, message, rows, retry);
  const toggle = iconButton('clock', t('chat.queue_title'), { class: 'iconbtn',
    'aria-expanded': 'false', 'aria-controls': panel.id, onclick: () => {
      if (panel.hidden) {
        panel.hidden = false;
        toggle.setAttribute('aria-expanded', 'true');
        load();
      } else close();
    } });
  let request = null;
  function close() {
    request?.abort();
    request = null;
    panel.hidden = true;
    toggle.setAttribute('aria-expanded', 'false');
    rows.replaceChildren();
    message.textContent = '';
  }
  async function load() {
    if (request || panel.hidden) return;
    const mine = new AbortController();
    request = mine;
    retry.hidden = true;
    rows.replaceChildren();
    message.textContent = t('common.loading');
    try {
      const { items, more } = await read(mine.signal);
      if (mine.signal.aborted) return;
      rows.replaceChildren(...items.map(item => h('li', null,
        h('span', { class: 'queue-state', text: t(item.status === 'sending' ? 'queue.sending'
          : item.delivery === 'steer' ? 'queue.steer' : 'queue.after') }),
        h('span', { text: item.text === null ? t('queue.long') : item.text || t('queue.no_text') }))));
      message.textContent = more ? t('queue.first') : items.length ? '' : t('queue.empty');
    } catch (error) {
      if (mine.signal.aborted) return;
      if (['forbidden', 'unauthorized', 'device_changed', 'not_found'].includes(error.code)) {
        accessError(error.code);
      } else {
        message.textContent = t(error.code === 'rate_limited' ? 'pair.rate_limited'
          : error.code === 'queue_changed' ? 'queue.changed' : 'read.failed');
        retry.hidden = false;
      }
    } finally {
      if (request === mine) request = null;
    }
  }
  function refresh() {
    if (panel.hidden) return;
    request?.abort();
    request = null;
    load();
  }
  return { panel, toggle, close, refresh };
}

function messageInput() {
  return h('textarea', { class: 'input', rows: '1', placeholder: t('chat.placeholder'), enterkeyhint: 'enter',
    autocapitalize: 'sentences', 'aria-label': t('chat.placeholder') });
}

function growInput(input) {
  input.style.height = 'auto';
  input.style.height = `${Math.min(input.scrollHeight, 160)}px`;
}

function phoneComposer(drafts, id, page, onAccepted, onUnsupported) {
  const row = drafts.get(id);
  const input = messageInput();
  const send = iconButton('up', t('chat.send'), { class: 'send', onclick: () => drafts.submit(id) });
  const retry = h('button', { class: 'btn', type: 'button', text: t('send.retry_previous'), onclick: () => drafts.submit(id, true) });
  const notice = h('span', { role: 'status' });
  const el = h('div', { class: 'composer' }, h('div', { class: 'send-notice' }, notice, retry), h('div', { class: 'box' }, input, send));

  function sync() {
    if (input.value !== row.text) input.value = row.text;
    const mayRetry = drafts.canRetry(row);
    // A pending attempt can still retrieve its receipt after the session changes.
    // Losing access or support clears loaded. A failed read of older messages
    // keeps the current conversation available.
    const maySend = page.loaded && drafts.canSubmit(row);
    if ((document.activeElement === retry && !mayRetry || document.activeElement === send && !maySend) &&
        document.activeElement.matches(':focus-visible')) input.focus({ preventScroll: true });
    send.disabled = !maySend;
    retry.hidden = !mayRetry;
    const key = row.request ? 'sending' : row.notice;
    // The transcript notice already explains a desktop-only chat.
    const showNotice = key && key !== 'chat_unsupported';
    notice.textContent = showNotice ? t(`send.${key}`) : '';
    notice.className = showNotice && !['sending', 'accepted'].includes(key) ? 'err' : '';
    growInput(input);
  }
  const changed = accepted => {
    sync();
    if (accepted) onAccepted();
    else if (row.notice === 'chat_unsupported') onUnsupported();
  };
  input.addEventListener('input', () => drafts.edit(id, input.value));
  row.notify = changed;
  sync();
  requestAnimationFrame(() => { if (input.isConnected) growInput(input); });
  return { el, sync, destroy() { if (row.notify === changed) row.notify = null; } };
}

function resultPanel(read) {
  const summary = h('summary', { text: t('chat.tool_result') });
  const output = h('div', { class: 'read-result-text', role: 'status' });
  const panel = h('details', { class: 'read-result' }, summary, output);
  let request;
  function clear() {
    request?.abort();
    panel.open = false;
    output.textContent = '';
  }
  panel.addEventListener('toggle', async () => {
    request?.abort();
    output.textContent = '';
    if (!panel.open || !panel.isConnected || document.hidden) return;
    const mine = request = new AbortController();
    output.textContent = t('common.loading');
    try {
      const text = await read(mine.signal);
      if (!mine.signal.aborted && panel.open) output.textContent = text ?? t('chat.no_result');
    } catch (error) {
      if (!mine.signal.aborted) output.textContent = t(['forbidden', 'not_found'].includes(error.code)
        ? 'chat.no_result' : 'read.failed');
    }
  });
  const hidden = () => { if (document.hidden) clear(); };
  document.addEventListener('visibilitychange', hidden);
  return { panel, clear, destroy() { clear(); document.removeEventListener('visibilitychange', hidden); } };
}

export function createReadChat(page, id, session, nav, readQueue, drafts, readResult) {
  const controls = readControls(page, update, 'chat.older');
  controls.more.className = 'older';
  function accessError(code) {
    replies.stop();
    page.cancel();
    page.clear();
    page.error = code;
    update();
    if (!['not_found', 'chat_unsupported'].includes(code)) page.onAccessError(code);
  }
  const result = resultPanel(readResult);
  const queue = queuePanel(readQueue, accessError);
  const header = chatHeader(nav, [queue.toggle, controls.refresh]);
  const messages = h('div', { class: 'read-messages' });
  const feed = h('div', { class: 'feed read-feed' }, controls.more, messages);
  const replies = followReply(page, publishLatest, accessError);
  const composer = drafts ? phoneComposer(drafts, id, page, () => {
    replies.start();
    if (!document.hidden) queue.refresh();
  }, () => accessError('chat_unsupported')) : null;
  const el = h('div', { class: 'view', onkeydown: event => {
    if (event.key === 'Escape' && !queue.panel.hidden) {
      event.preventDefault();
      queue.close();
      queue.toggle.focus({ preventScroll: true });
    }
  } }, header.el, queue.panel, result.panel, controls.notice, feed, composer?.el);
  let rendered;
  const bubble = m => messageBubble(m.role, m.text);
  function publishLatest(latest) {
    const atEnd = feed.scrollTop + feed.clientHeight >= feed.scrollHeight - 6;
    const preservingFocus = feed.contains(document.activeElement) || window.getSelection()?.isCollapsed === false;
    const readingHistory = page.paged || !atEnd || preservingFocus;
    if (page.loaded && page.next === latest.next && page.items.length === latest.items.length &&
        page.items.every((item, i) => item.role === latest.items[i].role && item.text === latest.items[i].text)) return;
    if (!readingHistory || !page.loaded) {
      page.items = latest.items;
      page.next = latest.next;
      page.paged = false;
    } else {
      const added = transcriptTail(page.items, latest.items, page.next === null && latest.next === null);
      if (!added?.length) return;
      if (!page.items.length) messages.replaceChildren();
      messages.append(...added.map(bubble));
      rendered = page.items = [...page.items, ...added];
      if (atEnd && !preservingFocus) feed.scrollTop = feed.scrollHeight;
    }
    page.loaded = true;
    page.error = null;
    update();
  }
  function update(older = false) {
    const anchor = older && !page.error && rendered?.length ? messages.firstElementChild : null;
    const relativeTop = () => anchor.getBoundingClientRect().top - feed.getBoundingClientRect().top;
    const oldTop = anchor && relativeTop();
    controls.sync();
    const inaccessible = ['forbidden', 'unauthorized', 'device_changed', 'not_found'].includes(page.error);
    if (composer) {
      const row = drafts.get(id);
      composer.el.hidden = drafts.closed || inaccessible || (!page.loaded && !row.attempt && !row.text);
      composer.sync();
    }
    result.panel.hidden = inaccessible || !page.loaded;
    if (result.panel.hidden) result.clear();
    if (inaccessible) {
      replies.stop();
      if (page.error === 'not_found') drafts?.remove(id);
      if (queue.panel.contains(document.activeElement)) queue.toggle.focus({ preventScroll: true });
      queue.close();
      session = null;
    }
    header.update(session, readSessionTitle(id, session?.title));
    if (rendered === page.items) return;
    if (anchor) {
      messages.prepend(...page.items.slice(0, page.items.length - rendered.length).map(bubble));
      feed.scrollTop += relativeTop() - oldTop;
    } else {
      messages.replaceChildren(...page.items.map(bubble));
      if (page.loaded && !page.items.length) messages.append(h('div', { class: 'empty' }, t('chat.empty')));
      feed.scrollTop = feed.scrollHeight;
    }
    rendered = page.items;
  }
  page.load(update);
  return { el, update, missing: () => accessError('not_found'), destroy() { result.destroy(); replies.stop(); composer?.destroy(); queue.close(); page.cancel(); } };
}

export function createChat(store, id, nav) {
  const expanded = new Set(); // tool_use ids opened by the user
  let stick = true;

  const feedEl = h('div', { class: 'feed', role: 'log', 'aria-live': 'polite' });
  const jump = iconButton('down', t('chat.to_end'), {
    class: 'jump', hidden: true,
    onclick: () => scrollToEnd(),
  });
  const cardsEl = h('div', { class: 'cards' });
  const queueEl = h('div', { class: 'queue' });
  const errEl = h('div', { class: 'err', role: 'alert', hidden: true });
  const input = messageInput();
  const sendMark = h('span', { class: 'send-mark' }, icon('up'));
  const sendWords = h('span', null, t('chat.queue'));
  const sendBtn = h('button', { class: 'send', type: 'button', onclick: () => submit(false) }, sendMark, sendWords);
  const steerBtn = h('button', { class: 'send alt', type: 'button', text: t('chat.steer'), hidden: true, onclick: () => submit(true) });
  const composer = h('div', { class: 'composer' }, errEl, h('div', { class: 'box' }, input, sendBtn, steerBtn));

  const header = chatHeader(nav);
  const el = h('div', { class: 'view' },
    header.el,
    h('div', { class: 'feedwrap' }, feedEl, jump),
    cardsEl,
    queueEl,
    composer);

  input.value = readDraft(id);
  if (pendingSends.has(id)) pendingSends.get(id).finish = finishSend;
  input.addEventListener('input', () => {
    const pending = pendingSends.get(id);
    if (pending) pending.edited = true;
    writeDraft(id, input.value);
    grow();
    refreshButtons();
  });
  feedEl.addEventListener('scroll', () => {
    stick = nearEnd();
    jump.hidden = stick;
  }, { passive: true });

  function nearEnd() {
    return feedEl.scrollTop + feedEl.clientHeight >= feedEl.scrollHeight - 80;
  }
  function scrollToEnd() {
    feedEl.scrollTop = feedEl.scrollHeight;
    stick = true;
    jump.hidden = true;
  }
  function grow() {
    growInput(input);
  }
  function busyNow() {
    const s = store.sessions.get(id);
    return Boolean(s) && (s.state === 'active' || s.state === 'waking');
  }
  function refreshButtons() {
    const busy = busyNow();
    const online = store.api.state === 'online';
    const hasText = input.value.trim().length > 0;
    const sending = pendingSends.has(id);
    composer.classList.toggle('busy', busy);
    sendMark.hidden = busy;
    sendWords.hidden = !busy;
    const label = busy ? t('chat.queue_after_turn') : t('chat.send');
    sendBtn.setAttribute('aria-label', label);
    sendBtn.title = label;
    sendBtn.disabled = sending || !online || !hasText;
    steerBtn.hidden = !busy;
    steerBtn.disabled = sending || !online || !hasText;
  }

  function finishSend(clearDraft, error) {
    if (clearDraft) {
      input.value = '';
      writeDraft(id, '');
      grow();
    }
    errEl.hidden = !error;
    errEl.textContent = error;
    refreshButtons();
  }

  async function submit(steer) {
    const text = input.value.trim();
    if (!text || pendingSends.has(id)) return;
    const pending = { finish: finishSend, edited: false };
    pendingSends.set(id, pending);
    errEl.hidden = true;
    refreshButtons();
    let sendError = '';
    try {
      await store.sendMessage(id, text, steer);
    } catch (error) {
      sendError = t('chat.send_failed', { reason: errorText(error) });
    } finally {
      pendingSends.delete(id);
      const clearDraft = !sendError && !pending.edited;
      if (pending.finish) pending.finish(clearDraft, sendError);
      else if (clearDraft) writeDraft(id, '');
    }
  }

  function toolLine(block) {
    const open = expanded.has(block.id);
    let detail = '';
    if (open) {
      try {
        detail = JSON.stringify(block.input, null, 2);
      } catch {
        detail = '';
      }
    }
    return h('div', { class: 'tool' },
      h('button', {
        type: 'button', 'aria-expanded': open ? 'true' : 'false', 'data-tool': block.id,
        onclick: () => {
          if (open) expanded.delete(block.id);
          else expanded.add(block.id);
          update();
        },
      }, icon('chevron'), h('span', { class: 'verb' }, block.name || 'tool'), h('span', { class: 'arg' }, toolArg(block.input))),
      open ? h('pre', null, clip(detail, 4000)) : null);
  }

  function renderItem(item) {
    const e = item.event;
    if (e.kind === 'user_message') return messageBubble('user', e.text || '');
    if (e.kind === 'assistant_message') {
      return (e.blocks || []).map((block) => {
        if (block.type === 'text' && block.text) return messageBubble('assistant', block.text);
        if (block.type === 'tool_use') return toolLine(block);
        return null; // reasoning stays on the machine
      });
    }
    if (e.kind === 'turn_completed') {
      const key = e.outcome === 'failed' ? 'chat.turn_failed' : e.outcome === 'interrupted' ? 'chat.turn_stopped' : 'chat.turn_done';
      const time = e.duration_ms ? duration(e.duration_ms) : clock(item.at);
      if (key === 'chat.turn_done' && time) {
        return h('div', { class: 'summary duration', title: t(key, { time }) }, icon('clock'),
          h('span', { class: 'sr-only' }, t(key, { time })), h('span', { 'aria-hidden': 'true' }, time));
      }
      return h('div', { class: `summary ${e.outcome === 'failed' ? 'bad' : ''}` }, t(key, { time }));
    }
    return null;
  }

  function updateFeed() {
    const feed = store.feeds.get(id);
    const wasAtEnd = !feed || !feed.loaded || stick;
    const kids = [];
    if (!feed || (!feed.loaded && !feed.error)) {
      kids.push(h('div', { class: 'empty' }, t('common.loading')));
    } else if (feed.error) {
      const notFound = feed.error.code === 'not_found';
      kids.push(h('div', { class: 'empty' }, h('b', null, notFound ? t('chat.not_found') : t('chat.load_failed', { reason: errorText(feed.error) }))));
    } else {
      if (feed.nextCursor) {
        kids.push(h('button', {
          class: 'older', type: 'button', disabled: feed.loading, text: t('chat.older'),
          onclick: () => store.loadOlder(id).catch(() => {}),
        }));
      }
      for (const item of feed.items) kids.push(renderItem(item));
      if (feed.live) kids.push(messageBubble('assistant', feed.live, true));
      if (!feed.items.length && !feed.live) kids.push(h('div', { class: 'empty' }, t('chat.empty')));
    }
    const focusedTool = document.activeElement?.dataset.tool;
    feedEl.replaceChildren(...kids.flat(Infinity).filter(Boolean));
    if (focusedTool) feedEl.querySelector(`[data-tool="${CSS.escape(focusedTool)}"]`)?.focus({ preventScroll: true });
    if (wasAtEnd) scrollToEnd();
  }

  function update() {
    header.update(store.sessions.get(id));

    updateFeed();

    cardsEl.replaceChildren(...store.pendingFor(id).map((card) => pendingCard(store, card)));

    const queued = store.queues.get(id) || [];
    queueEl.replaceChildren(...queued.map((item) => h('div', { class: 'qitem' },
      h('span', { class: 't' }, item.text),
      h('span', { class: 'k' }, item.delivery === 'steer' ? t('chat.queue_steer') : t('chat.queue_after')),
      iconButton('close', t('chat.queue_cancel'), {
        class: 'iconbtn',
        onclick: () => store.cancelQueued(id, item.id).catch(() => {}),
      }))));
    queueEl.hidden = !queued.length;

    refreshButtons();
  }

  requestAnimationFrame(() => {
    if (!input.isConnected) return;
    grow();
  });
  update();
  store.openSession(id);
  return {
    el,
    update,
    destroy() {
      const pending = pendingSends.get(id);
      if (pending?.finish === finishSend) pending.finish = null;
      store.closeSession(id);
    },
  };
}

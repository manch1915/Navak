// Page state: sessions, pending approvals, open feeds and queues, kept in step with the engine.
// Views read from here and subscribe to changes; only this module calls the engine.

import { ApiError, attemptFingerprint, sessionId } from './api.js';
import { uuid } from './dom.js';

const TRANSCRIPT_PAGE = 60;
const MAX_FEED_ITEMS = 400; // a phone does not need the whole history in memory

const DEVICE_DRAFTS = 'navak.phone.drafts';

/** Text lives in memory. On reload an opaque receipt can recognize a manually retyped message. */
export class PhoneDrafts {
  constructor(scope, send, accessLost) {
    this.scope = scope;
    this.send = send;
    this.accessLost = accessLost;
    this.rows = new Map();
    try {
      const saved = JSON.parse(sessionStorage.getItem(DEVICE_DRAFTS));
      if (saved?.scope !== scope || !Array.isArray(saved.attempts)) { PhoneDrafts.forget(); return; }
      for (const receipt of saved.attempts) {
        const { session: id, operation, digest } = receipt;
        if (!sessionId(id) || !sessionId(operation) || typeof digest !== 'string' || !/^[0-9a-f]{64}$/.test(digest)) continue;
        const state = this.get(id);
        state.attempt = { id: operation, digest, text: null, edited: false };
        state.notice = 'reenter';
      }
      this.save();
    } catch { PhoneDrafts.forget(); }
  }

  static forget() {
    try { sessionStorage.removeItem(DEVICE_DRAFTS); } catch { /* memory-only tab */ }
  }

  get(id) {
    if (!this.rows.has(id)) this.rows.set(id, { text: '', revision: 0, attempt: null, request: null, notice: '', notify: null });
    return this.rows.get(id);
  }

  save() {
    const attempts = [];
    for (const [session, { attempt }] of this.rows) {
      if (attempt?.digest) attempts.push({ session, operation: attempt.id, digest: attempt.digest });
    }
    try {
      if (attempts.length) sessionStorage.setItem(DEVICE_DRAFTS, JSON.stringify({ scope: this.scope, attempts }));
      else PhoneDrafts.forget();
    } catch {
      // Avoid restoring an older operation if this tab's quota or storage permissions change.
      PhoneDrafts.forget();
    }
  }

  edit(id, text) {
    if (this.closed) return;
    const row = this.get(id);
    row.text = text;
    row.revision++;
    if (row.attempt?.text === null) row.notice = 'reenter';
    else if (row.attempt) row.attempt.edited = true;
    else row.notice = '';
    row.notify?.();
  }

  canSubmit(row) {
    return Boolean(!row.request && row.text.trim() && (!row.attempt ||
      row.notice === 'different' || (row.notice === 'send_conflict' && row.text !== row.attempt.text)));
  }

  canRetry(row) {
    return Boolean(!row.request && row.attempt && row.notice !== 'send_conflict' &&
      (row.attempt.text !== null || (row.text.trim() && row.notice !== 'different')));
  }

  async submit(id, retry = false) {
    if (this.closed) return;
    const row = this.get(id);
    if (retry ? !this.canRetry(row) : !this.canSubmit(row)) return;
    if (!retry) row.attempt = { id: uuid(), text: row.text, digest: null, edited: false };
    const attempt = row.attempt;
    const text = attempt.text ?? row.text;
    const revision = row.revision;
    const request = new AbortController();
    row.request = request;
    row.notice = '';
    row.notify?.();
    let accepted = false;
    try {
      if (attempt.text === null || !attempt.digest) {
        if (text.length > 4096) {
          if (attempt.digest) { row.notice = 'different'; return; }
          throw new ApiError('too_large');
        }
        const digest = await attemptFingerprint(this.scope, id, attempt.id, text);
        if (request.signal.aborted) return;
        if (attempt.digest && attempt.digest !== digest) {
          row.notice = row.revision === revision ? 'different' : 'reenter';
          return;
        }
        attempt.text = text;
        attempt.edited ||= row.revision !== revision;
        attempt.digest = digest;
        this.save();
      }
      await this.send(id, text, attempt.id, request.signal);
      if (request.signal.aborted) return;
      accepted = true;
      if (!attempt.edited) row.text = '';
      row.attempt = null;
      row.notice = 'accepted';
    } catch (error) {
      if (request.signal.aborted) return;
      const code = error.code;
      if (['unauthorized', 'forbidden', 'device_changed', 'not_found'].includes(code)) {
        this.remove(id);
        this.accessLost(id, code);
        return;
      }
      if (['too_large', 'bad_request', 'chat_unsupported'].includes(code)) row.attempt = null;
      row.notice = ['send_conflict', 'too_large', 'bad_request', 'rate_limited', 'chat_unsupported'].includes(code) ? code : 'unconfirmed';
    } finally {
      if (!request.signal.aborted) {
        row.request = null;
        this.save();
        row.notify?.(accepted);
      }
    }
  }

  remove(id) {
    const row = this.rows.get(id);
    if (!row || this.closed) return;
    row.request?.abort();
    Object.assign(row, { request: null, text: '', attempt: null, notice: '' });
    row.notify?.();
    if (!row.notify) this.rows.delete(id);
    this.save();
  }

  close() {
    this.closed = true;
    for (const row of this.rows.values()) {
      row.request?.abort();
      Object.assign(row, { request: null, text: '', attempt: null, notice: '' });
      row.notify?.();
    }
    this.rows.clear();
  }
}

/** Only an explicit press can fetch another page. A detached view ignores late replies. */
export class ReadPage {
  constructor(read, merge, onAccessError) {
    this.read = read;
    this.merge = merge;
    this.onAccessError = onAccessError;
    this.request = null;
    this.clear();
  }

  clear() {
    this.items = [];
    this.next = null;
    this.loaded = false;
    this.error = null;
    this.retryMore = false;
    this.cursor = null;
    this.paged = false;
  }

  async load(update, more = false, canReplace) {
    if (this.background && !canReplace) this.cancel();
    if (this.request || (more && this.next === null)) return;
    const mine = new AbortController();
    this.request = mine;
    this.error = null;
    this.background = Boolean(canReplace);
    let paint = !canReplace;
    if (paint) update();
    try {
      const page = await this.read(more ? this.next : null, mine.signal);
      if (mine.signal.aborted || (canReplace && !canReplace())) return;
      this.items = more ? this.merge(this.items, page.items) : page.items;
      this.next = page.next;
      this.loaded = true;
      this.paged = more;
      if (!more) this.cursor = page.cursor ?? null;
      paint = true;
      return 'published';
    } catch (error) {
      if (mine.signal.aborted) return;
      if (canReplace && error.code === 'list_changed') return 'list_changed';
      if (['unauthorized', 'device_changed', 'forbidden'].includes(error.code)) {
        this.clear();
        this.onAccessError(error.code);
      } else if (['not_found', 'history_unavailable', 'chat_unsupported', 'pending_changed'].includes(error.code)) {
        this.clear();
      }
      this.retryMore = more && this.next !== null;
      this.error = error.code || 'failed';
      paint = true;
    } finally {
      if (this.request === mine) {
        this.request = null;
        this.background = false;
        if (paint) update(more);
      }
    }
  }

  cancel() {
    this.request?.abort();
    this.request = null;
    this.background = false;
  }
}

/** Stable key of a finished feed item, same rule as the engine's `item_key`. */
function itemKey(event) {
  if (!event) return null;
  if ((event.kind === 'user_message' || event.kind === 'assistant_message') && event.id) return `m:${event.id}`;
  if (event.kind === 'tool_result' && event.tool_use_id) return `r:${event.tool_use_id}`;
  if (event.kind === 'turn_completed' && event.id) return `t:${event.id}`;
  return null;
}

export class Store {
  constructor(api) {
    this.api = api;
    this.sessions = new Map();
    this.projects = new Map();
    this.requests = new Map();
    this.outbox = new Map();
    this.feeds = new Map();
    this.queues = new Map();
    this.listReady = false;
    this.listError = null;
    this.watching = null; // session id whose events are subscribed
    this.listeners = new Set();
    this.scheduled = false;
    this.operationIds = new Map();
    api.on('event', (ev) => this.onEvent(ev.event, ev.data));
    api.on('open', () => this.resync());
  }

  subscribe(fn) {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  /** Notify views once per frame, however many events arrived. */
  changed() {
    if (this.scheduled) return;
    this.scheduled = true;
    requestAnimationFrame(() => {
      this.scheduled = false;
      for (const fn of this.listeners) fn();
    });
  }

  // --- loading -----------------------------------------------------------

  /** After every (re)connection: subscribe, then read everything again. */
  async resync() {
    try {
      await Promise.all([this.api.call('engine.subscribe'), this.api.call('summaries.subscribe')]);
      await this.loadList();
      if (this.watching) {
        const id = this.watching;
        await this.api.call('events.subscribe', { session_id: id });
        await this.loadFeed(id);
      }
    } catch (error) {
      this.listError = error;
      this.changed();
    }
  }

  async loadList() {
    const [projects, page, requests, outbox] = await Promise.all([
      this.api.call('projects.list'),
      this.api.call('sessions.summaries', { limit: 100 }),
      this.api.call('requests.list', {}),
      this.api.call('outbox.list', { state: 'pending' }),
    ]);
    this.projects = new Map((projects || []).map((p) => [p.id, p]));
    this.sessions = new Map((page.summaries || []).filter((s) => !s.archived).map((s) => [s.id, s]));
    this.requests = new Map((requests || []).map((r) => [r.id, r]));
    this.outbox = new Map(((outbox && outbox.entries) || []).filter((e) => e.state === 'pending').map((e) => [e.id, e]));
    this.listReady = true;
    this.listError = null;
    this.changed();
  }

  /** Forget everything, for sign-out: nothing of the old device stays in memory. */
  reset() {
    this.sessions.clear();
    this.projects.clear();
    this.requests.clear();
    this.outbox.clear();
    this.feeds.clear();
    this.queues.clear();
    this.operationIds.clear();
    this.listReady = false;
    this.watching = null;
    this.changed();
  }

  feed(id) {
    let feed = this.feeds.get(id);
    if (!feed) {
      feed = { items: [], keys: new Set(), live: '', nextCursor: null, loaded: false, loading: false, error: null, buffer: null };
      this.feeds.set(id, feed);
    }
    return feed;
  }

  /** Start watching one session: its feed, queue and live events. */
  async openSession(id) {
    this.watching = id;
    const feed = this.feed(id);
    feed.buffer = [];
    // Not connected yet: `resync` subscribes and loads the feed as soon as the link is up.
    if (this.api.state !== 'online') return;
    try {
      await this.api.call('events.subscribe', { session_id: id });
      await this.loadFeed(id);
      this.api.call('sessions.mark_read', { id }).catch(() => {});
    } catch (error) {
      feed.error = error;
      feed.buffer = null;
      this.changed();
    }
  }

  /** Stop watching `id`. The new screen may already have started watching another session. */
  closeSession(id) {
    if (this.watching === id) this.watching = null;
    if (id && this.api.state === 'online') this.api.call('events.unsubscribe', { session_id: id }).catch(() => {});
  }

  async loadFeed(id) {
    const feed = this.feed(id);
    feed.loading = true;
    feed.buffer ||= [];
    const [page, queue] = await Promise.all([
      this.api.call('sessions.transcript', { id, limit: TRANSCRIPT_PAGE }),
      this.api.call('queue.list', { id }),
    ]);
    feed.items = [];
    feed.keys = new Set();
    feed.live = '';
    for (const item of page.items || []) this.addItem(feed, item);
    feed.nextCursor = page.next_cursor || null;
    // Events that arrived while the page was in flight: dedupe by key handles the overlap.
    for (const item of feed.buffer) this.addItem(feed, item);
    feed.buffer = null;
    feed.loaded = true;
    feed.loading = false;
    feed.error = null;
    this.queues.set(id, (queue || []).filter((q) => q.status === 'queued' || q.status === 'sending'));
    this.changed();
  }

  async loadOlder(id) {
    const feed = this.feed(id);
    if (!feed.nextCursor || feed.loading) return;
    feed.loading = true;
    this.changed();
    try {
      const page = await this.api.call('sessions.transcript', { id, before: feed.nextCursor, limit: TRANSCRIPT_PAGE });
      const older = [];
      for (const item of page.items || []) {
        const key = itemKey(item.event);
        if (key && feed.keys.has(key)) continue;
        if (key) feed.keys.add(key);
        older.push(item);
      }
      feed.items = [...older, ...feed.items];
      feed.nextCursor = page.next_cursor || null;
    } finally {
      feed.loading = false;
      this.changed();
    }
  }

  addItem(feed, item) {
    const event = item.event;
    if (!event) return;
    const key = itemKey(event);
    if (key) {
      if (feed.keys.has(key)) return;
      feed.keys.add(key);
    }
    if (event.kind === 'user_message' || event.kind === 'assistant_message' || event.kind === 'tool_result' || event.kind === 'turn_completed') {
      feed.items.push(item);
      if (feed.items.length > MAX_FEED_ITEMS) feed.items.splice(0, feed.items.length - MAX_FEED_ITEMS);
    }
  }

  // --- events ------------------------------------------------------------

  onEvent(name, data) {
    switch (name) {
      case 'session.event': return this.onSessionEvent(data);
      case 'session.state': {
        const s = this.sessions.get(data.session_id);
        if (s) this.sessions.set(s.id, { ...s, state: data.state });
        return this.changed();
      }
      case 'session.created':
      case 'session.updated': {
        const row = data.session;
        if (row && !row.archived) this.sessions.set(row.id, { ...(this.sessions.get(row.id) || {}), ...row });
        return this.changed();
      }
      case 'session.deleted':
      case 'summary.removed':
        this.sessions.delete(data.session_id);
        return this.changed();
      case 'summary.changed': {
        const row = data.summary;
        if (row.archived) this.sessions.delete(row.id);
        else this.sessions.set(row.id, row); // whole row: absent `attention` means cleared
        return this.changed();
      }
      case 'summary.reset':
        return void this.loadList().catch(() => {});
      case 'queue.changed':
        if (this.watching === data.session_id) {
          this.api.call('queue.list', { id: data.session_id })
            .then((q) => {
              this.queues.set(data.session_id, (q || []).filter((i) => i.status === 'queued' || i.status === 'sending'));
              this.changed();
            })
            .catch(() => {});
        }
        return;
      case 'request.opened':
        this.requests.set(data.request.id, data.request);
        return this.changed();
      case 'request.closed':
        this.requests.delete(data.request_id);
        return this.changed();
      case 'outbox.added':
      case 'outbox.changed':
        if (data.entry.state === 'pending') this.outbox.set(data.entry.id, data.entry);
        else this.outbox.delete(data.entry.id);
        return this.changed();
      default:
        // engine.notice and the many events this page does not show.
    }
  }

  onSessionEvent({ session_id: id, event, at, seq }) {
    const feed = this.feeds.get(id);
    if (!feed || !event) return;
    const item = { at, seq, event };
    if (feed.buffer) {
      feed.buffer.push(item);
      return;
    }
    if (event.kind === 'text_delta' && !event.parent_tool_use_id) {
      feed.live += event.text || '';
    } else if (event.kind === 'assistant_message' && !event.parent_tool_use_id) {
      feed.live = '';
      this.addItem(feed, item);
    } else if (event.kind === 'turn_completed') {
      feed.live = '';
      this.addItem(feed, item);
    } else {
      this.addItem(feed, item);
    }
    this.changed();
  }

  // --- selectors ---------------------------------------------------------

  projectName(session) {
    const p = this.projects.get(session.project_id);
    return p ? p.name : '';
  }

  /** Requests and outbox entries waiting, newest decision-worthy first (oldest waiting first). */
  pendingCards() {
    const cards = [];
    for (const r of this.requests.values()) cards.push({ type: 'request', at: r.opened_at || 0, item: r });
    for (const e of this.outbox.values()) cards.push({ type: 'outbox', at: e.created_at || 0, item: e });
    return cards.sort((a, b) => a.at - b.at);
  }

  pendingFor(sessionId) {
    return this.pendingCards().filter((c) => c.item.session_id === sessionId);
  }

  groups() {
    const attention = [];
    const working = [];
    const other = [];
    for (const s of this.sessions.values()) {
      if (s.attention) attention.push(s);
      else if (s.state === 'active' || s.state === 'waking') working.push(s);
      else other.push(s);
    }
    const weight = (s) => (s.attention.reason === 'permission' || s.attention.reason === 'question' ? 0 : 1);
    attention.sort((a, b) => weight(a) - weight(b) || (a.attention.since || 0) - (b.attention.since || 0));
    const byActivity = (a, b) => (b.last_activity_at || 0) - (a.last_activity_at || 0);
    working.sort(byActivity);
    other.sort(byActivity);
    return { attention, working, other };
  }

  // --- actions -----------------------------------------------------------

  /** Send a message; `steer` puts it into the running turn. Returns the queue item. */
  async sendMessage(id, text, steer) {
    const params = { id, text, client_message_id: uuid() };
    if (steer) {
      params.delivery = 'steer';
      params.steer = true;
    }
    const item = await this.api.call('sessions.send', params);
    if (item && item.status === 'queued') {
      const list = this.queues.get(id) || [];
      if (!list.some((q) => q.id === item.id)) this.queues.set(id, [...list, item]);
      this.changed();
    }
    return item;
  }

  async cancelQueued(sessionId, itemId) {
    await this.api.call('queue.cancel', { item_id: itemId });
    this.queues.set(sessionId, (this.queues.get(sessionId) || []).filter((q) => q.id !== itemId));
    this.changed();
  }

  /** Only `allow_once` and `deny` exist on the phone; the engine refuses anything else for Remote. */
  async answerRequest(request, decision) {
    if (decision !== 'allow_once' && decision !== 'deny') throw new ApiError('forbidden', 'decision');
    try {
      await this.api.call('requests.answer', { request_id: request.id, decision });
    } catch (error) {
      if (error.code === 'not_found') {
        // Answered on the machine in the meantime: nothing left to do.
        this.requests.delete(request.id);
        this.changed();
        return;
      }
      throw error;
    }
    this.requests.delete(request.id);
    this.changed();
  }

  /** The same operation id is reused for a retry of the same press, so a lost reply cannot send twice. */
  async decideOutbox(entry, decision) {
    const key = `${entry.id}:${entry.revision}:${decision}`;
    let operationId = this.operationIds.get(key);
    if (!operationId) {
      operationId = uuid();
      this.operationIds.set(key, operationId);
    }
    await this.api.call('outbox.decide', {
      id: entry.id,
      decision,
      operation_id: operationId,
      expected_revision: entry.revision,
    });
    this.outbox.delete(entry.id);
    this.changed();
  }
}

import assert from 'node:assert/strict';
import test from 'node:test';
import { device, rejectPending, readPending, readQueue, readSessions, readTranscript, waitForListChange } from '../js/api.js';
import { followList } from '../js/list-live.js';

globalThis.location = new URL('https://phone.test/?lang=en');
globalThis.document = Object.assign(new EventTarget(), { documentElement: {} });
const { ReadPage } = await import('../js/model.js');
const id = '450be31b-2459-4bb4-8dac-ae9281ec66c1';
const marker = { device_id: '01'.repeat(16), origin_proof: '02'.repeat(16), name: 'Fixture' };
const session = { id, state: 'idle', title: 'Notes', last_activity_at: 42 };

function grant(t) {
  device.save(marker);
  t.after(() => device.clear());
  return new AbortController().signal;
}

test('pending decisions use the approval grant and only accept the bounded read projection', async t => {
  const signal = grant(t);
  const approved = { ...marker, scopes: ['approve'] };
  const item = { kind: 'permission', at: 123, title: 'Fixture' };
  let reply = { items: [item, { ...item, kind: 'outbox' }], next_cursor: null };
  const fetch = t.mock.method(globalThis, 'fetch', async (path, opts) => {
    assert.equal(path, '/v1/read');
    assert.equal(opts.headers['X-Navak-Method'], 'phone.pending');
    assert.deepEqual(JSON.parse(opts.body), { before: null, limit: 20 });
    return Response.json(reply);
  });
  await assert.rejects(readPending({ ...marker, scopes: ['read', 'send'] }, null, signal), { code: 'forbidden' });
  assert.equal(fetch.mock.callCount(), 0);
  assert.deepEqual(await readPending(approved, null, signal), { items: reply.items, next: null });
  for (const invalid of [{ ...item, input: {} }, { ...item, kind: 'question' }, { ...item, title: 'я'.repeat(129) }]) {
    reply = { items: [invalid], next_cursor: null };
    await assert.rejects(readPending(approved, null, signal), { code: 'failed' });
  }
  reply = { items: [item], next_cursor: 1 };
  await assert.rejects(readPending(approved, null, signal), { code: 'failed' });
});

test('reject sends only the displayed ticket and requires an exact affirmative receipt', async t => {
  const signal = grant(t);
  const approved = { ...marker, scopes: ['approve'] };
  const ticket = ['a'.repeat(60), '1800000000000', 'b'.repeat(43)].join('.');
  let receipt = { rejected: true };
  let status = 200;
  const fetch = t.mock.method(globalThis, 'fetch', async (url, init) => {
    assert.equal(url, '/v1/reject');
    assert.equal(init.headers['X-Navak-Device-Proof'], marker.origin_proof);
    assert.deepEqual(JSON.parse(init.body), { ticket });
    assert.equal(init.headers['X-Navak-Method'], undefined);
    return Response.json(receipt, { status });
  });
  for (const scopes of [[], ['read'], ['send'], ['read','send']]) {
    await assert.rejects(rejectPending({ ...marker, scopes }, ticket, signal), { code: 'forbidden' });
  }
  await assert.rejects(rejectPending(approved, 'other', signal), { code: 'bad_request' });
  assert.equal(fetch.mock.callCount(), 0);
  await rejectPending(approved, ticket, signal);
  receipt = { rejected: true, other: 1 };
  await assert.rejects(rejectPending(approved, ticket, signal), { code: 'unconfirmed' });
  receipt = { rejected: true, delivery: 'unconfirmed' };
  await assert.rejects(rejectPending(approved, ticket, signal), { code: 'denied_delivery_unconfirmed' });
  status = 409;
  await assert.rejects(rejectPending(approved, ticket, signal), { code: 'pending_changed' });
  device.clear();
  await assert.rejects(rejectPending(approved, ticket, signal), { code: 'device_changed' });
  assert.equal(fetch.mock.callCount(), 4);
});

test('pending pagination replaces the page and retries a stale cursor from the start', async t => {
  const signal = grant(t);
  const approved = { ...marker, scopes: ['approve'] };
  const cursor = 'b'.repeat(60);
  const row = { kind: 'outbox', title: 'Fixture', at: 100 };
  const first = { items: Array(20).fill(row), next_cursor: cursor };
  const last = { items: [{ ...row, at: 10 }], next_cursor: null };
  const replies = [first, last, first, null, first];
  const requests = [];
  t.mock.method(globalThis, 'fetch', async (_, opts) => {
    requests.push(JSON.parse(opts.body).before);
    const reply = replies.shift();
    return reply ? Response.json(reply) : new Response(null, { status: 409 });
  });
  const page = new ReadPage(before => readPending(approved, before, signal), (_, next) => next, assert.fail);
  const draw = () => {};
  await page.load(draw);
  await page.load(draw, true);
  assert.deepEqual(page.items, last.items);
  assert.equal(page.next, null);
  await page.load(draw, true);
  await page.load(draw);
  await page.load(draw, true);
  assert.equal(page.error, 'pending_changed');
  assert.deepEqual(page.items, []);
  assert.equal(page.retryMore, false);
  await page.load(draw, page.retryMore);
  assert.deepEqual(requests, [null, cursor, null, cursor, null]);
});

test('the event stream carries only a fixed change signal and two origin-bound credentials', async t => {
  const signal = grant(t);
  const cursor = 'a'.repeat(22);
  let chunks;
  t.mock.method(globalThis, 'fetch', async (path, opts) => {
    assert.equal(path, '/v1/list/events');
    assert.equal(opts.credentials, 'same-origin');
    assert.equal(opts.mode, 'same-origin');
    assert.equal(opts.redirect, 'error');
    assert.equal(opts.headers['X-Navak-Device-Proof'], marker.origin_proof);
    assert.deepEqual(JSON.parse(opts.body), { cursor });
    assert.equal(opts.signal, signal);
    return new Response(new ReadableStream({ start(controller) {
      for (const text of chunks) controller.enqueue(new TextEncoder().encode(text));
      controller.close();
    } }), { headers: { 'content-type': 'text/event-stream' } });
  });
  chunks = [': re', 'ady\n', '\nevent: list.ch', 'anged\ndata: {}\n\n'];
  assert.equal(await waitForListChange(marker, cursor, signal), true);
  chunks = [': ready\n\n'];
  assert.equal(await waitForListChange(marker, cursor, signal), false);
  for (chunks of [[], [': ready\n\n', 'event: list.changed\ndata: {"extra":true}\n\n'],
    ['x'.repeat(129)], [': ready\n\n', 'unfinished']]) {
    await assert.rejects(waitForListChange(marker, cursor, signal), { code: 'failed' });
  }
});

test('a focused or scrolled list defers repaint and leaving cancels the next subscription', async t => {
  const windowEvents = new EventTarget();
  const subscribe = (type, fn) => windowEvents.addEventListener(type, fn);
  const unsubscribe = (type, fn) => windowEvents.removeEventListener(type, fn);
  Object.assign(globalThis, { addEventListener: subscribe, removeEventListener: unsubscribe });
  t.mock.timers.enable({ apis: ['Date', 'setTimeout'] });
  const tick = async ms => { t.mock.timers.tick(ms); await Promise.resolve(); await Promise.resolve(); };
  let canReplace = false;
  const labels = [];
  const watched = [];
  let release;
  const page = new ReadPage(async () => ({ items: [session], next: null, cursor: 'new' }), null, assert.fail);
  page.cursor = 'old';
  page.loaded = true;
  const live = followList(page, (cursor, signal) => {
    watched.push({ cursor, signal });
    return new Promise(resolve => { release = resolve; });
  }, () => canReplace, dirty => labels.push(dirty), () => live.sync());
  t.after(() => {
    live.stop();
    delete globalThis.addEventListener;
    delete globalThis.removeEventListener;
  });
  live.sync();
  await tick(10);
  release(true);
  await tick(10);
  assert.deepEqual(labels, [true]);
  assert.equal(page.cursor, 'old');
  canReplace = true;
  live.sync();
  await tick(500);
  assert.deepEqual(labels, [true, false]);
  assert.equal(page.cursor, 'new');
  live.stop();
  assert.equal(watched.length, 1);
  let stream;
  const leaving = followList(page, (_cursor, signal) => {
    stream = signal;
    return new Promise(resolve => signal.addEventListener('abort', () => resolve(false)));
  }, () => true, assert.fail, assert.fail);
  leaving.sync();
  await tick(10);
  leaving.stop();
  assert.ok(stream.aborted);
});

test('a live refresh that finishes after scrolling or keyboard focus keeps the displayed rows', async () => {
  let finish;
  let idle = true;
  const page = new ReadPage(() => new Promise(resolve => { finish = resolve; }), null, assert.fail);
  page.items = [session];
  page.cursor = 'old';
  const initial = page.items;
  const loading = page.load(assert.fail, false, () => idle);
  idle = false;
  finish({ items: [], next: null, cursor: 'new' });
  await loading;
  assert.equal(page.items, initial);
  assert.equal(page.cursor, 'old');
});

test('list conflicts preserve focused rows and transcript conflicts keep their original meaning', async t => {
  const signal = grant(t);
  t.mock.method(globalThis, 'fetch', async () => new Response(null, { status: 409 }));
  await assert.rejects(readSessions(marker, 0, signal), { code: 'list_changed' });
  await assert.rejects(readTranscript(marker, id, null, signal), { code: 'history_unavailable' });
  let rejectRead;
  let idle = true;
  const page = new ReadPage(() => new Promise((_, reject) => { rejectRead = reject; }), null, assert.fail);
  Object.assign(page, { items: [session], next: 50, cursor: 'old', loaded: true });
  const initial = page.items;
  const refresh = page.load(assert.fail, false, () => idle);
  idle = false;
  rejectRead(Object.assign(new Error(), { code: 'list_changed' }));
  assert.equal(await refresh, 'list_changed');
  assert.equal(page.items, initial);
  assert.deepEqual([page.cursor, page.loaded, page.next, page.error], ['old', true, 50, null]);
});

test('one background retry waits for idle focus and two list conflicts return to the subscription', async t => {
  const events = new EventTarget();
  Object.assign(globalThis, { addEventListener: events.addEventListener.bind(events),
    removeEventListener: events.removeEventListener.bind(events) });
  t.mock.timers.enable({ apis: ['Date', 'setTimeout'] });
  const tick = async ms => { t.mock.timers.tick(ms); for (let i = 0; i < 6; ++i) await Promise.resolve(); };
  const reads = [];
  const watches = [];
  const page = new ReadPage(() => new Promise((resolve, reject) => reads.push({ resolve, reject })), null, assert.fail);
  Object.assign(page, { cursor: 'before', items: [session], loaded: true });
  let idle = true;
  const live = followList(page, () => new Promise(resolve => watches.push(resolve)), () => idle,
    () => {}, () => live.sync());
  t.after(() => {
    live.stop();
    delete globalThis.addEventListener;
    delete globalThis.removeEventListener;
  });
  const conflict = Object.assign(new Error(), { code: 'list_changed' });
  live.sync(); await tick(1);
  watches[0](true); await tick(1); await tick(400);
  assert.equal(reads.length, 1);
  idle = false;
  reads[0].reject(conflict); await tick(1); await tick(2000);
  assert.equal(reads.length, 1);
  assert.deepEqual(page.items, [session]);
  idle = true;
  live.sync(); await tick(1);
  assert.equal(reads.length, 2);
  reads[1].reject(conflict); await tick(1); await tick(14900);
  assert.equal(watches.length, 1);
  await tick(101);
  assert.equal(watches.length, 2);
  assert.equal(reads.length, 2);
  watches[1](true); await tick(1); await tick(401);
  reads[2].resolve({ cursor: 'fresh', items: [], next: null });
  await tick(1);
  assert.equal(page.cursor, 'fresh');
});

test('a withdrawn read grant clears a retained page even during background refresh', async () => {
  for (const code of ['forbidden', 'unauthorized']) {
    const page = new ReadPage(async () => { throw Object.assign(new Error(), { code }); }, null,
      status => assert.equal(status, code));
    Object.assign(page, { cursor: 'before', items: [session], loaded: true });
    await page.load(() => {}, false, () => false);
    assert.deepEqual([page.cursor, page.loaded, page.items], [null, false, []]);
  }
});

test('the open queue accepts only bounded text and delivery state from the current grant', async t => {
  const signal = grant(t);
  const row = { status: 'sending', delivery: 'steer', text: 'Visible' };
  let payload = { items: [row, { ...row, text: null }], more: false };
  let count = 0;
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    ++count;
    assert.equal(url, '/v1/read');
    assert.equal(options.method, 'POST');
    assert.deepEqual(JSON.parse(options.body), { id });
    assert.equal(options.headers['X-Navak-Method'], 'queue.list');
    assert.equal(options.headers['X-Navak-Device-Proof'], marker.origin_proof);
    assert.equal(options.signal, signal);
    return Response.json(payload);
  });
  await assert.rejects(readQueue(marker, id.toUpperCase(), signal), { code: 'not_found' });
  assert.equal(count, 0);
  assert.deepEqual(await readQueue(marker, id, signal), payload);
  for (payload of [
    { items: Array(21).fill(row), more: true }, { items: [], more: true },
    { items: [{ ...row, status: 'done' }], more: false },
    { items: [{ ...row, text: 'я'.repeat(257) }], more: false },
    { items: [{ ...row, attachments: [] }], more: false }, { items: [{ ...row, delivery: 'unknown' }], more: false },
  ]) await assert.rejects(readQueue(marker, id, signal), { code: 'failed' });
});

test('unnamed sessions use the UUID tail while a supplied title stays intact', async () => {
  const { readSessionTitle } = await import('../js/i18n.js');
  const first = '01940030-645f-7698-a4d9-bc9f12345678';
  const second = '01940030-645f-7698-a4d9-d31d87654321';
  assert.equal(readSessionTitle(first, ''), 'Session · 12345678');
  assert.equal(readSessionTitle(second, ' '), 'Session · 87654321');
  assert.equal(readSessionTitle(second), 'Session · 87654321');
  assert.equal(readSessionTitle(first, 'Release notes'), 'Release notes');
});

test('only the two read projections are fetched with bounded pages and origin proof', async t => {
  const signal = grant(t);
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    assert.equal(url, '/v1/read');
    assert.equal(options.method, 'POST');
    assert.equal(options.credentials, 'same-origin');
    assert.equal(options.mode, 'same-origin');
    assert.equal(options.redirect, 'error');
    assert.equal(options.cache, 'no-store');
    assert.equal(options.signal, signal);
    const method = options.headers['X-Navak-Method'];
    assert.deepEqual(options.headers, {
      'X-Navak-Method': method, 'X-Navak-Device-Proof': marker.origin_proof, 'content-type': 'application/json',
    });
    calls.push([method, JSON.parse(options.body)]);
    return Response.json(method === 'sessions.list' ? { sessions: [session], next_offset: calls.length === 1 ? 50 : null }
      : { messages: [{ role: 'assistant', text: 'Reply' }], next_cursor: calls.length === 3 ? 'older' : null });
  });
  const first = await readSessions(marker, null, signal);
  assert.deepEqual(first.items, [session]);
  await readSessions(marker, first.next, signal);
  const feed = await readTranscript(marker, id, null, signal);
  assert.deepEqual(feed.items, [{ role: 'assistant', text: 'Reply' }]);
  await readTranscript(marker, id, feed.next, signal);
  await assert.rejects(readTranscript(marker, 'invalid', null, signal), { code: 'not_found' });
  assert.deepEqual(calls, [
    ['sessions.list', { offset: 0, limit: 50 }], ['sessions.list', { offset: 50, limit: 50 }],
    ['sessions.transcript', { id, before: null, limit: 30 }], ['sessions.transcript', { id, before: 'older', limit: 30 }],
  ]);
});

test('read failures expose status only, and replies for a replaced grant are discarded', async t => {
  const signal = grant(t);
  let reply;
  t.mock.method(globalThis, 'fetch', () => new Promise(resolve => { reply = resolve; }));
  for (const [status, code] of [[401, 'unauthorized'], [403, 'forbidden'], [409, 'history_unavailable'],
    [429, 'rate_limited'], [503, 'unavailable']]) {
    const loading = readTranscript(marker, id, null, signal);
    reply(new Response('private diagnostic', { status }));
    await assert.rejects(loading, { code, message: code });
  }
  const replacement = { ...marker, origin_proof: '03'.repeat(16) };
  for (const status of [200, 401]) {
    device.save(marker);
    const loading = readSessions(marker, null, signal);
    device.save(replacement);
    reply(Response.json({ sessions: [session], next_offset: null }, { status }));
    await assert.rejects(loading, { code: 'device_changed' });
    assert.deepEqual(device.load(), replacement);
  }
});

test('invalid pages cannot enqueue another read or turn a session identifier into a route', async t => {
  const signal = grant(t);
  let result;
  t.mock.method(globalThis, 'fetch', async () => Response.json(result));
  for (result of [{ sessions: [{ ...session, id: '/private' }], next_offset: null },
    { sessions: Array(51).fill(session), next_offset: 52 }, { sessions: [], next_offset: -2 }]) {
    await assert.rejects(readSessions(marker, null, signal), { code: 'failed' });
  }
  for (result of [{ messages: [{ role: 'system', text: 'hidden' }], next_cursor: null },
    { messages: Array(31).fill({ role: 'assistant', text: 'x' }), next_cursor: null },
    { messages: [], next_cursor: 'already-used' }]) {
    await assert.rejects(readTranscript(marker, id, 'already-used', signal), { code: 'failed' });
  }
});

test('switching views aborts the old page, including a late 401 after the next view opens', async () => {
  const calls = [];
  const denied = [];
  const page = new ReadPage((cursor, signal) => new Promise((resolve, reject) => {
    calls.push({ cursor, signal, resolve, reject });
  }), (recent, older) => [...older, ...recent], code => denied.push(code));
  let updates = 0;
  const update = () => { updates++; };
  const old = page.load(update);
  await page.load(update);
  assert.equal(calls.length, 1);
  page.cancel();
  const fresh = page.load(update);
  calls[1].resolve({ items: ['new'], next: 'previous' });
  await fresh;
  calls[0].reject(Object.assign(new Error(), { code: 'unauthorized' }));
  await old;
  assert.ok(calls[0].signal.aborted);
  assert.deepEqual(denied, []);
  assert.deepEqual(page.items, ['new']);
  assert.equal(updates, 3);
  const older = page.load(update, true);
  assert.equal(calls[2].cursor, 'previous');
  calls[2].reject(Object.assign(new Error(), { code: 'unavailable' }));
  await older;
  assert.deepEqual(page.items, ['new']);
  const retry = page.load(update, page.retryMore);
  assert.equal(calls[3].cursor, 'previous');
  calls[3].resolve({ items: ['old'], next: null });
  await retry;
  assert.deepEqual(page.items, ['old', 'new']);
  await page.load(update, true);
  assert.equal(calls.length, 4);
});
test('an open chat survives a temporary older-page error and closes for an unsupported archive', async () => {
  const page = new ReadPage(async cursor => {
    if (cursor === null) return { items: ['visible'], next: 'older' };
    throw Object.assign(new Error(), { code: failure });
  }, (items, more) => [...more, ...items], assert.fail);
  let failure = 'unavailable';
  const update = () => {};
  await page.load(update);
  await page.load(update, true);
  assert.equal(page.error, 'unavailable');
  assert.equal(page.loaded, true);
  assert.deepEqual(page.items, ['visible']);
  failure = 'chat_unsupported';
  await page.load(update, true);
  assert.equal(page.loaded, false);
  assert.deepEqual(page.items, []);
});

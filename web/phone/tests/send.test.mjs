import assert from 'node:assert/strict';
import test from 'node:test';
import { ApiError, canSend, device, draftScope, readTranscript, sendDeviceText, sessionId } from '../js/api.js';
import { followReply, transcriptTail } from '../js/list-live.js';

globalThis.location = new URL('https://phone.test/?lang=en');
globalThis.document = { documentElement: {} };
const { PhoneDrafts } = await import('../js/model.js');
const id = 'dfdbc625-d89f-4395-b4ee-ecae88819114';
const other = '7cf097b9-2fce-4dee-8e87-debe979b7ea5';
const key = '22222222-2222-4222-8222-222222222222';
const marker = { device_id: '11'.repeat(16), origin_proof: '22'.repeat(16), name: 'fixture', scopes: ['read', 'send'] };

function visibleTab(t) {
  const previous = globalThis.document;
  const tab = Object.assign(new EventTarget(), { hidden: false, documentElement: {} });
  globalThis.document = tab;
  t.after(() => { globalThis.document = previous; });
  t.mock.timers.enable({ apis: ['Date', 'setTimeout'] });
  return async ms => { t.mock.timers.tick(ms); await new Promise(resolve => setImmediate(resolve)); };
}

function storage(t, name) {
  const entries = new Map();
  const previous = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, { configurable: true, value: {
    getItem: k => entries.get(k) ?? null,
    setItem: (k, v) => entries.set(k, v),
    removeItem: k => entries.delete(k),
  } });
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, name, previous);
    else delete globalThis[name];
  });
  return entries;
}

test('the real transport sends exact text and IDs only, requires both scopes and bounds the encoded JSON', async t => {
  device.save(marker);
  t.after(() => device.clear());
  const signal = new AbortController().signal;
  const requests = [];
  t.mock.method(globalThis, 'fetch', async (path, opts) => {
    requests.push(JSON.parse(opts.body));
    assert.equal(path, '/v1/send');
    assert.equal(opts.method, 'POST');
    assert.equal(opts.mode, 'same-origin');
    assert.equal(opts.credentials, 'same-origin');
    assert.equal(opts.cache, 'no-store');
    assert.equal(opts.redirect, 'error');
    assert.deepEqual(opts.headers, { 'X-Navak-Device-Proof': marker.origin_proof, 'content-type': 'application/json' });
    return Response.json({ accepted: true, client_message_id: key });
  });
  const text = '  кофе "в пути"\n  ';
  await sendDeviceText(marker, id, text, key, signal);
  assert.deepEqual(requests, [{ id, text, client_message_id: key }]);
  const overhead = JSON.stringify({ id, text: '', client_message_id: key }).length;
  await sendDeviceText(marker, id, 'a'.repeat(4096 - overhead), key, signal);
  for (const oversized of ['a'.repeat(4097 - overhead), '☕'.repeat(1400), '"'.repeat(2200)]) {
    await assert.rejects(sendDeviceText(marker, id, oversized, key, signal), { code: 'too_large' });
  }
  for (const invalid of [' ', '\n', null]) {
    await assert.rejects(sendDeviceText(marker, id, invalid, key, signal), { code: 'bad_request' });
  }
  await assert.rejects(sendDeviceText(marker, '../', 'x', key, signal), { code: 'bad_request' });
  await assert.rejects(sendDeviceText(marker, id, 'x', key + 'x', signal), { code: 'bad_request' });
  for (let bits = 0; bits < 8; bits++) {
    const grant = { ...marker, scopes: ['read', 'send', 'approve'].filter((_, n) => bits & (1 << n)) };
    assert.equal(Boolean(canSend(grant)), (bits & 3) === 3);
    if (!canSend(grant)) await assert.rejects(sendDeviceText(grant, id, text, key, signal), { code: 'forbidden' });
  }
  assert.equal(requests.length, 2);
});

test('a desktop-only chat preserves the grant and the text of a refused new message', async t => {
  device.save(marker);
  t.after(() => device.clear());
  t.mock.method(globalThis, 'fetch', async () => new Response('{}', { status: 422 }));
  await assert.rejects(readTranscript(marker, id, null, new AbortController().signal), { code: 'chat_unsupported' });
  const drafts = new PhoneDrafts('fixture', (...args) => sendDeviceText(marker, ...args), assert.fail);
  drafts.edit(id, 'keep this draft');
  await drafts.submit(id);
  const row = drafts.get(id);
  assert.equal(row.text, 'keep this draft');
  assert.equal(row.notice, 'chat_unsupported');
  assert.equal(row.attempt, null);
  assert.equal(drafts.canRetry(row), false);
  assert.equal(device.load().device_id, marker.device_id);
  drafts.close();
});

test('receipts must match the attempt and a replaced device cannot complete an older send', async t => {
  device.save(marker);
  t.after(() => device.clear());
  let reply;
  t.mock.method(globalThis, 'fetch', () => new Promise(resolve => { reply = resolve; }));
  const send = () => sendDeviceText(marker, id, 'note', key, new AbortController().signal);
  for (const response of [
    Response.json({ accepted: false, client_message_id: key }), Response.json({ accepted: true, client_message_id: other }),
    Response.json({ accepted: true, client_message_id: key, unexpected: 'private' }),
    Response.json({ accepted: true, client_message_id: key }, { status: 202 }),
  ]) {
    const sent = send();
    reply(response);
    await assert.rejects(sent, { code: 'unconfirmed' });
  }
  for (const [status, code] of [[400, 'bad_request'], [401, 'unauthorized'], [403, 'forbidden'], [404, 'not_found'],
    [409, 'send_conflict'], [413, 'too_large'], [429, 'rate_limited'], [503, 'unavailable']]) {
    const sent = send();
    reply(new Response('private response body', { status }));
    await assert.rejects(sent, { code, message: code });
  }
  const late = send();
  device.save({ ...marker, origin_proof: '33'.repeat(16) });
  reply(Response.json({ accepted: true, client_message_id: key }));
  await assert.rejects(late, { code: 'device_changed' });
  await assert.rejects(send(), { code: 'device_changed' });
});

test('editing or leaving the chat while a send is pending preserves the later draft; double taps send once', async () => {
  let finish;
  const started = Promise.withResolvers();
  const calls = [];
  const drafts = new PhoneDrafts('one', (...args) => {
    calls.push(args);
    started.resolve();
    return new Promise(resolve => { finish = resolve; });
  }, assert.fail);
  drafts.edit(id, ' first ');
  const sending = drafts.submit(id);
  await drafts.submit(id);
  await started.promise;
  drafts.get(id).notify = null;
  drafts.edit(other, 'another chat');
  drafts.edit(id, 'next message');
  const updated = [];
  drafts.get(id).notify = accepted => updated.push(accepted);
  finish();
  await sending;
  assert.equal(calls.length, 1);
  assert.equal(calls[0][1], ' first ');
  assert.ok(sessionId(calls[0][2]));
  assert.deepEqual(updated, [true]);
  assert.equal(drafts.get(id).text, 'next message');
  assert.equal(drafts.get(other).text, 'another chat');
  drafts.close();
});

test('tab storage contains only an opaque binding, IDs and a fingerprint; re-entry must match before retry', async t => {
  const tab = storage(t, 'sessionStorage');
  const disk = storage(t, 'localStorage');
  const scope = await draftScope(marker);
  const calls = [];
  let reject = true;
  const send = async (...args) => { calls.push(args.slice(0, 3)); if (reject) throw new TypeError('private detail'); };
  let drafts = new PhoneDrafts(scope, send, assert.fail);
  const original = ' private message\nwith whitespace ';
  drafts.edit(id, original);
  assert.equal(tab.size, 0);
  await drafts.submit(id);
  assert.equal(drafts.get(id).notice, 'unconfirmed');
  drafts.edit(id, 'later draft');
  drafts.edit(other, 'unsent other conversation');
  const encoded = tab.get('navak.phone.drafts');
  for (const content of ['private message', 'with whitespace', 'later draft', 'unsent other conversation', marker.origin_proof, marker.name]) {
    assert.ok(!encoded.includes(content));
  }
  const record = JSON.parse(encoded);
  assert.deepEqual(Object.keys(record).sort(), ['attempts', 'scope']);
  assert.deepEqual(Object.keys(record.attempts[0]).sort(), ['digest', 'operation', 'session']);
  assert.match(record.attempts[0].digest, /^[0-9a-f]{64}$/);
  assert.equal(record.attempts[0].operation, calls[0][2]);
  assert.equal(record.attempts.length, 1);
  drafts.close();
  assert.equal(disk.size, 0);
  assert.ok(!JSON.stringify([...tab]).includes(marker.origin_proof));
  drafts = new PhoneDrafts(scope, send, assert.fail);
  assert.equal(drafts.get(id).text, '');
  assert.equal(drafts.get(id).notice, 'reenter');
  await drafts.submit(id, true);
  drafts.edit(id, original.trim());
  await drafts.submit(id);
  await drafts.submit(id, true);
  assert.equal(drafts.get(id).notice, 'different');
  assert.equal(calls.length, 1);
  reject = false;
  drafts.edit(id, original);
  await drafts.submit(id);
  assert.equal(calls.length, 1);
  await drafts.submit(id, true);
  assert.deepEqual(calls[1], calls[0]);
  assert.equal(drafts.get(id).text, '');
  drafts.edit(id, 'later draft');
  await drafts.submit(id);
  assert.notEqual(calls[2][2], calls[0][2]);
  assert.equal(drafts.get(id).text, '');
  assert.equal(tab.size, 0);
});

test('a new grant cannot restore old text, and an old response cannot overwrite its draft', async t => {
  storage(t, 'sessionStorage');
  let finish;
  const started = Promise.withResolvers();
  const old = new PhoneDrafts(await draftScope(marker), () => new Promise(resolve => { finish = resolve; started.resolve(); }), assert.fail);
  old.edit(id, 'old profile');
  const inFlight = old.submit(id);
  await started.promise;
  old.close();
  const scope = await draftScope({ ...marker, origin_proof: '44'.repeat(16) });
  const fresh = new PhoneDrafts(scope, assert.fail, assert.fail);
  assert.equal(fresh.get(id).text, '');
  fresh.edit(id, 'new profile');
  finish();
  await inFlight;
  assert.equal(fresh.get(id).text, 'new profile');
  assert.equal(new PhoneDrafts(scope, assert.fail, assert.fail).get(id).text, '');
});

test('legacy tab entries containing source text are removed without displaying it', t => {
  const tab = storage(t, 'sessionStorage');
  tab.set('navak.phone.drafts', JSON.stringify({ scope: 'old', rows: [[id, { text: 'legacy private text' }]] }));
  const drafts = new PhoneDrafts('old', assert.fail, assert.fail);
  assert.equal(drafts.get(id).text, '');
  assert.equal(tab.size, 0);
});

test('an explicit conflict keeps the draft and prevents a fresh ID for the same message', async () => {
  const sent = [];
  const drafts = new PhoneDrafts('one', async (_id, text, key) => {
    sent.push([text, key]);
    throw new ApiError('send_conflict');
  }, assert.fail);
  drafts.edit(id, 'original');
  await drafts.submit(id);
  await drafts.submit(id);
  assert.equal(drafts.get(id).text, 'original');
  assert.equal(drafts.get(id).notice, 'send_conflict');
  assert.equal(sent.length, 1);
  drafts.edit(id, 'changed');
  await drafts.submit(id);
  assert.equal(sent.length, 2);
  assert.notEqual(sent[0][1], sent[1][1]);
});

test('a revoked send removes the inaccessible tab draft and reports only the status', async t => {
  const tab = storage(t, 'sessionStorage');
  const errors = [];
  const drafts = new PhoneDrafts('one', async () => { throw new ApiError('unauthorized', 'private details'); },
    (id, code) => errors.push([id, code]));
  drafts.edit(id, 'private draft');
  const row = drafts.get(id);
  await drafts.submit(id);
  assert.deepEqual(errors, [[id, 'unauthorized']]);
  assert.equal(row.text, '');
  assert.equal(row.attempt, null);
  assert.equal(tab.size, 0);
});

test('a timed-out fetch leaves an explicitly retryable attempt in the current chat', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  device.save(marker);
  t.after(() => device.clear());
  const started = Promise.withResolvers();
  t.mock.method(globalThis, 'fetch', (_path, { signal }) => {
    started.resolve();
    return new Promise((_resolve, reject) => signal.addEventListener('abort', () => reject(signal.reason), { once: true }));
  });
  const drafts = new PhoneDrafts('one', (id, text, key, signal) => sendDeviceText(marker, id, text, key, signal), assert.fail);
  drafts.edit(id, 'timeout fixture');
  const sent = drafts.submit(id);
  const original = drafts.get(id).attempt.id;
  await started.promise;
  t.mock.timers.tick(20_001);
  await sent;
  assert.equal(drafts.get(id).notice, 'unconfirmed');
  assert.equal(drafts.get(id).attempt.id, original);
  assert.equal(drafts.get(id).text, 'timeout fixture');
});

test('a tab with storage disabled keeps drafts and retry identity in memory across chat navigation', async t => {
  const old = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
  Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, get() { throw Error('blocked'); } });
  t.after(() => {
    if (old) Object.defineProperty(globalThis, 'sessionStorage', old);
    else delete globalThis.sessionStorage;
  });
  const calls = [];
  const drafts = new PhoneDrafts('memory', async (...args) => {
    calls.push(args.slice(0, 3));
    if (calls.length === 1) throw Error('link closed');
  }, assert.fail);
  drafts.edit(id, 'original');
  await drafts.submit(id);
  drafts.edit(id, 'new draft');
  drafts.edit(other, 'another draft');
  await drafts.submit(id, true);
  assert.deepEqual(calls[0], calls[1]);
  assert.equal(drafts.get(id).text, 'new draft');
  assert.equal(drafts.get(other).text, 'another draft');
});

test('one accepted send displays a later assistant reply with read requests and stops after a bounded window', async t => {
  const tick = visibleTab(t);
  device.save(marker);
  t.after(() => device.clear());
  const sent = [];
  let reads = 0;
  const user = { role: 'user', text: 'hello' }, reply = { role: 'assistant', text: 'late answer' };
  t.mock.method(globalThis, 'fetch', async (path, options) => {
    const body = JSON.parse(options.body);
    if (path === '/v1/send') {
      sent.push(body);
      return Response.json({ accepted: true, client_message_id: body.client_message_id });
    }
    assert.equal(path, '/v1/read');
    assert.equal(options.headers['X-Navak-Method'], 'sessions.transcript');
    assert.deepEqual(body, { id, before: null, limit: 30 });
    return Response.json({ messages: ++reads === 1 ? [user] : [user, reply], next_cursor: null });
  });
  const page = { items: [], read: (before, signal) => readTranscript(marker, id, before, signal) };
  const watch = followReply(page, latest => { page.items = latest.items; }, assert.fail);
  const drafts = new PhoneDrafts('fixture', (id, value, op, signal) => sendDeviceText(marker, id, value, op, signal), assert.fail);
  drafts.get(id).notify = accepted => { if (accepted) watch.start(); };
  drafts.edit(id, user.text);
  await drafts.submit(id);
  drafts.edit(id, 'my next draft');
  await tick(0);
  assert.deepEqual(page.items, [user]);
  await tick(3000);
  assert.deepEqual(page.items, [user, reply]);
  for (const delay of [6000, 10000, 15000, 20000, 25000, 30000, 120000]) await tick(delay);
  assert.equal(reads, 8);
  assert.equal(sent.length, 1);
  assert.equal(drafts.get(id).text, 'my next draft');
  watch.stop();
});

test('leaving, hiding or losing access stops the reply wait and discards late in-flight reads', async t => {
  const tick = visibleTab(t);
  for (const reason of ['leave', 'hidden', 'revoked', 'deadline']) {
    document.hidden = false;
    const pending = Promise.withResolvers();
    const calls = [];
    const published = [];
    const denied = [];
    const page = { items: [], read: (_before, signal) => { calls.push(signal); return pending.promise; } };
    const watch = followReply(page, latest => published.push(latest), code => denied.push(code));
    watch.start();
    await tick(3000);
    assert.equal(calls.length, 1);
    if (reason === 'leave') watch.stop();
    if (reason === 'hidden') { document.hidden = true; document.dispatchEvent(new Event('visibilitychange')); }
    if (reason === 'deadline') await tick(120000);
    if (reason === 'revoked') pending.reject(new ApiError('forbidden'));
    else {
      assert.equal(calls[0].aborted, true);
      pending.resolve({ items: [{ role: 'assistant', text: 'old answer' }] });
    }
    await tick(0);
    document.hidden = false;
    document.dispatchEvent(new Event('visibilitychange'));
    await tick(200000);
    assert.deepEqual(denied, reason === 'revoked' ? ['forbidden'] : []);
    assert.equal(calls.length, 1);
    assert.equal(published.length, 0);
    watch.stop();
  }
});

test('a background snapshot cannot replace a newer manual page; a scrolled history needs a unique continuation', async t => {
  const tick = visibleTab(t);
  const pending = Promise.withResolvers();
  const page = { items: [], read: () => pending.promise };
  const watch = followReply(page, assert.fail, assert.fail);
  watch.start();
  await tick(0);
  page.items = [{ role: 'user', text: 'fresh page' }];
  pending.resolve({ items: [] });
  await tick(0);
  watch.stop();
  const old = { role: 'user', text: 'old' }, next = { role: 'assistant', text: 'next' };
  assert.deepEqual(transcriptTail([next, old], [old, next]), [next]);
  assert.equal(transcriptTail([old, old], [old, old, next]), null);
  assert.deepEqual(transcriptTail([old, old], [old, old, next], true), [next]);
  assert.equal(transcriptTail([old], [next]), null);
});

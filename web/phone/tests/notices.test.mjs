import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';
import { createHash } from 'node:crypto';
import test from 'node:test';
import { device, forgetDevice } from '../js/api.js';
globalThis.location = new URL('https://phone.test/?lang=en');
globalThis.document = { documentElement: {} };
const { createNotices, forgetNotices, previousNotices } = await import('../js/notices.js');

class Element {
  attributes = new Map();
  listeners = new Map();
  children = [];
  setAttribute(k, v) { this.attributes.set(k, String(v)); if (k === 'disabled') this.disabled = true; }
  addEventListener(k, listener) { this.listeners.set(k, listener); }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
}
const marker = { device_id: '01'.repeat(16), origin_proof: '02'.repeat(16), name: 'Fixture', scopes: ['read'] };
const application = 'BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4';
function setup(t, permission = async () => 'granted', initial = { enabled: false }, onEvent) {
  let state = initial;
  globalThis.location = new URL('https://phone.test/?lang=en');
  t.mock.method(globalThis, 'fetch', async (path, options) => {
    assert.ok(path === '/v1/push' || path === '/v1/device/forget');
    assert.equal(options.credentials, 'same-origin');
    assert.equal(options.headers['X-Navak-Device-Proof'], marker.origin_proof);
    const input = JSON.parse(options.body);
    calls.push(path === '/v1/device/forget' ? 'forget' : input.op);
    if (input.op === 'subscribe') {
      assert.deepEqual(input.subscription, subscription.toJSON());
      assert.equal(input.application_key, application);
    }
    if (input.op === 'subscribe') {
      const { endpoint, keys } = input.subscription;
      state = { enabled: true, fingerprint: createHash('sha256').update([endpoint, keys.p256dh, keys.auth].join('\0')).digest('hex') };
    }
    if (input.op === 'remove') {
      assert.equal(input.fingerprint, state.fingerprint);
      state = { enabled: false };
    }
    const value = input.op === 'key' ? { enabled: false, key: application } : state;
    return new Response(JSON.stringify(value));
  });
  const calls = [];
  let subscribed = false;
  let registered = false;
  const subscription = {
    options: { applicationServerKey: Buffer.from(application, 'base64url') },
    toJSON: () => ({ endpoint: 'https://web.push.apple.com/public-test-fixture', keys: { p256dh: application, auth: 'BTBZMqHH6r4Tts7J_aSIgg' } }),
    unsubscribe: async () => { calls.push('unsubscribe'); subscribed = false; return true; },
  };
  const reg = {
    scope: 'https://phone.test/', active: { scriptURL: 'https://phone.test/sw.js' },
    pushManager: {
      getSubscription: async () => subscribed ? subscription : null,
      subscribe: async ({ userVisibleOnly, applicationServerKey }) => {
        assert.equal(userVisibleOnly, true);
        assert.deepEqual(Buffer.from(applicationServerKey), Buffer.from(application, 'base64url'));
        calls.push('browser-subscribe'); subscribed = true; return subscription;
      },
    },
  };
  const worker = {
    getRegistration: async () => registered ? reg : undefined,
    register: async (path, options) => {
      assert.equal(path, '/sw.js'); assert.equal(options.scope, '/');
      registered = true; calls.push('register'); return reg;
    },
    ready: Promise.resolve(reg),
  };
  const globals = {
    Node: Element, document: { documentElement: {}, createElement: () => new Element(), createElementNS: () => new Element() },
    isSecureContext: true, PushManager: class {}, Notification: { requestPermission: () => { calls.push('permission'); return permission(); } },
    navigator: { language: 'en', serviceWorker: worker },
  };
  if (onEvent) globals.addEventListener = onEvent;
  for (const [k, value] of Object.entries(globals)) {
    const before = Object.getOwnPropertyDescriptor(globalThis, k);
    Object.defineProperty(globalThis, k, { value, configurable: true });
    t.after(() => { if (before) Object.defineProperty(globalThis, k, before); else delete globalThis[k]; });
  }
  device.save(marker);
  t.after(() => device.clear());
  return calls;
}

test('notifications require a gesture and matching device, then explicitly unsubscribe', async t => {
  const calls = setup(t);
  const control = createNotices(marker);
  await new Promise(setImmediate);
  assert.deepEqual(calls, ['status']);
  assert.equal(control.button.attributes.get('aria-pressed'), 'false');
  await control.button.listeners.get('click')();
  assert.deepEqual(calls, ['status', 'permission', 'register', 'key', 'browser-subscribe', 'subscribe']);
  assert.equal(control.button.attributes.get('aria-pressed'), 'true');
  assert.equal(control.button.attributes.get('aria-label'), 'Disable notifications');
  await control.button.listeners.get('click')();
  assert.deepEqual(calls.slice(-2), ['remove', 'unsubscribe']);
  assert.equal(control.button.attributes.get('aria-pressed'), 'false');
  control.close();
});

test('an old server subscription stays visible and can be stopped without a local registration', async t => {
  const calls = setup(t, undefined, { enabled: true, fingerprint: 'a'.repeat(64) });
  const control = createNotices(marker);
  await new Promise(setImmediate);
  assert.equal(control.button.attributes.get('aria-pressed'), 'true');
  assert.equal(control.notice.hidden, false);
  await control.button.listeners.get('click')();
  assert.deepEqual(calls, ['status', 'remove']);
  assert.equal(control.button.attributes.get('aria-pressed'), 'false');
  control.close();
});

test('returning to an open page reconciles the device with the saved delivery', async t => {
  const state = { enabled: false };
  let focused;
  const calls = setup(t, undefined, state, (name, fn) => { if (name === 'focus') focused = fn; });
  const control = createNotices(marker);
  await new Promise(setImmediate);
  state.enabled = true;
  state.fingerprint = 'b'.repeat(64);
  await focused();
  assert.deepEqual(calls, ['status', 'status']);
  assert.equal(control.button.attributes.get('aria-pressed'), 'true');
  control.close();
});

test('pairing stops before replacing the cookie if the only old subscription cannot be removed', async t => {
  setup(t);
  device.clear(marker);
  const subscription = { unsubscribe: async () => false };
  await assert.rejects(forgetNotices(null, new AbortController().signal, subscription, true), { code: 'failed' });
});

test('confirmed pairing drops only the previous notification subscription', async t => {
  const calls = setup(t);
  const control = createNotices(marker);
  await new Promise(setImmediate);
  await control.button.listeners.get('click')();
  const previous = await previousNotices();
  assert.ok(previous);
  const fresh = { ...marker, device_id: '03'.repeat(16), origin_proof: '04'.repeat(16) };
  device.save(fresh);
  const signal = new AbortController().signal;
  await assert.rejects(forgetNotices(marker, signal, previous), { code: 'device_changed' });
  assert.equal(calls.includes('unsubscribe'), false);
  await forgetNotices(fresh, signal, previous);
  assert.equal(calls.at(-1), 'unsubscribe');
  assert.equal(await previousNotices(), null);
  assert.equal(calls.filter(c => c === 'permission').length, 1);
  control.close();
});

test('denial and a device change during a system prompt never create a subscription', async t => {
  let grant = async () => 'denied';
  const calls = setup(t, () => grant());
  const control = createNotices(marker);
  await new Promise(setImmediate);
  await control.button.listeners.get('click')();
  assert.equal(control.notice.hidden, false);
  grant = async () => {
    device.save({ ...marker, origin_proof: '03'.repeat(16) });
    return 'granted';
  };
  await control.button.listeners.get('click')();
  assert.deepEqual(calls, ['status', 'permission', 'permission']);
  control.close();
});

test('forgetting a phone unsubscribes from the operating system and clears the server subscription', async t => {
  const calls = setup(t);
  const control = createNotices(marker);
  await new Promise(setImmediate);
  await control.button.listeners.get('click')();
  await forgetNotices(marker, new AbortController().signal);
  await forgetDevice(marker, new AbortController().signal);
  assert.deepEqual(calls.slice(-2), ['unsubscribe', 'forget']);
  control.close();
});

test('the service worker displays fixed text and opens only the Navak home', async () => {
  const handlers = {}, notices = [], opened = [];
  const self = {
    navigator: { language: 'ru-RU' }, location: new URL('https://phone.test/'),
    addEventListener(k, f) { handlers[k] = f; },
    registration: { showNotification: async (title, options) => notices.push({ title, ...options }) },
    clients: { matchAll: async () => [], openWindow: async url => opened.push(url) },
  };
  vm.runInNewContext(await readFile(new URL('../sw.js', import.meta.url), 'utf8'), { self, URL });
  let pending;
  const waitUntil = promise => { pending = promise; };
  handlers.push({ data: { json: () => ({ type: 'waiting', body: 'private fixture' }) }, waitUntil });
  assert.equal(notices.length, 0);
  handlers.push({ data: { json: () => ({ type: 'waiting' }) }, waitUntil });
  await pending;
  assert.equal(notices[0].title, 'Navak');
  assert.equal(notices[0].body, 'Ждёт ответа');
  handlers.notificationclick({ notification: { close() {}, data: { url: 'https://example.invalid/' } }, waitUntil });
  await pending;
  assert.deepEqual(opened, ['/']);
  assert.deepEqual(Object.keys(handlers).sort(), ['notificationclick', 'push']);
});

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { device, forgetDevice, pair, pairingDigits, restoreDevice } from '../js/api.js';

const vector = JSON.parse(readFileSync(new URL('../../../crates/navak-remote/tests/fixtures/phone-check-v1.json', import.meta.url), 'utf8'));
const code = vector.code;
const id = '01'.repeat(16);
const proof = 'a3'.repeat(32);
const deviceId = '02'.repeat(16);
const originProof = 'be'.repeat(16);
const marker = { device_id: deviceId, origin_proof: originProof, name: 'Fixture' };

function expectedDigits(code, key) {
  const digest = createHash('sha256').update('skiff-pair-check-v1\0').update(code)
    .update(Buffer.from([0])).update(key).digest();
  return String(digest.readUInt16BE() % 100).padStart(2, '0');
}

test('phone derives both check digits from the QR and the raw public key', async () => {
  const key = Buffer.from(vector.key_hex, 'hex');
  assert.equal(await pairingDigits(code, key), vector.digits);
});

test('only confirmed claims finish and return a validated origin proof', async t => {
  const address = new URL('https://phone.test/');
  storage(t, 'localStorage', true);
  const memory = storage(t, 'sessionStorage');
  Object.defineProperty(globalThis, 'location', { value: address, configurable: true });
  t.after(() => { delete globalThis.location; });

  let answerDigits;
  let status = 'refused';
  let mismatch = false;
  let finishProof = originProof;
  let removalUnavailable = false;
  const requests = [];
  t.mock.method(globalThis, 'fetch', async (path, options) => {
    requests.push(path);
    assert.equal(options.credentials, 'same-origin');
    assert.equal(options.redirect, 'error');
    assert.equal(options.cache, 'no-store');
    assert.ok(!path.includes(code) && !path.includes(proof));
    let reply;
    if (path === '/v1/pair/claim') {
      const claim = JSON.parse(options.body);
      assert.equal(claim.code, code);
      assert.equal(claim.name, 'Fixture');
      assert.match(claim.key_hex, /^04[0-9a-f]{128}$/);
      answerDigits = expectedDigits(code, Buffer.from(claim.key_hex, 'hex'));
      reply = { pairing_id: id, claim_secret: proof, expires_at: Date.now() + 60000,
                check_code: mismatch ? 'invalid' : answerDigits };
    } else if (path === '/v1/pair/status?id=' + id) {
      assert.equal(options.method, 'GET');
      assert.equal(options.headers['X-Claim-Secret'], proof);
      reply = { state: status };
    } else if (path === '/v1/push') {
      assert.equal(options.headers['X-Navak-Device-Proof'], originProof);
      assert.deepEqual(JSON.parse(options.body), { op: 'remove' });
      if (removalUnavailable) return new Response(null, { status: 503 });
      reply = { enabled: false };
    } else {
      assert.equal(path, '/v1/pair/finish');
      assert.deepEqual(JSON.parse(options.body), { pairing_id: id, claim_secret: proof });
      reply = { device_id: deviceId, origin_proof: finishProof };
    }
    return Response.json(reply);
  });
  const check = digits => assert.equal(digits, answerDigits);
  await assert.rejects(pair(code, 'Fixture', check), { code: 'denied' });
  assert.ok(!requests.includes('/v1/pair/finish'));
  mismatch = true;
  const last = requests.length;
  await assert.rejects(pair(code, 'Fixture', () => assert.fail('unverified code shown')), { code: 'bad_code' });
  assert.deepEqual(requests.slice(last), ['/v1/pair/claim']);
  mismatch = false;
  status = 'confirmed';
  const result = await pair(code, 'Fixture', check);
  assert.deepEqual(result, { device_id: deviceId, origin_proof: originProof });
  device.save({ ...result, name: 'Fixture' });
  assert.deepEqual(device.load(), marker);
  assert.equal(memory.get('navak.device'), JSON.stringify(marker));
  removalUnavailable = true;
  await assert.rejects(pair(code, 'Fixture', check), { code: 'unavailable' });
  assert.equal(requests.at(-1), '/v1/push');
  removalUnavailable = false;
  finishProof = proof; // a full bearer value must never be accepted as an origin proof
  await assert.rejects(pair(code, 'Fixture', check, undefined, async previous => {
    assert.deepEqual(previous, marker);
    requests.push('local-unsubscribe');
  }), { code: 'failed' });
  assert.deepEqual(requests.slice(-3), ['/v1/push', 'local-unsubscribe', '/v1/pair/finish']);
});

function storage(t, name, blocked = false) {
  const map = new Map();
  const previous = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, { configurable: true, get: () => {
    if (blocked) throw new Error('storage blocked');
    return {
      getItem: key => map.get(key) ?? null,
      setItem: (key, value) => map.set(key, value),
      removeItem: key => map.delete(key),
    };
  } });
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, name, previous);
    else delete globalThis[name];
  });
  return map;
}

function checkOptions(opts, expected) {
  assert.equal(opts.credentials, 'same-origin');
  assert.equal(opts.mode, 'same-origin');
  assert.equal(opts.redirect, 'error');
  assert.equal(opts.cache, 'no-store');
  assert.equal(opts.headers['X-Navak-Device-Proof'], expected);
}

function welcome(info, version = { major: 1, minor: 60 }) {
  return Response.json({ id: 1, result: { protocol_version: version, device: info } });
}

test('both legacy stores are scrubbed; only origin proof and public identity travel between tabs', async t => {
  const local = storage(t, 'localStorage');
  const session = storage(t, 'sessionStorage');
  local.set('navak.device', JSON.stringify({ device_id: deviceId, token: proof }));
  session.set('navak.device', JSON.stringify({ device_id: deviceId, name: 'old' }));
  assert.equal(device.load(), null);
  assert.equal(local.size + session.size, 0);
  device.save({ ...marker, token: proof, ignored: 'extraneous' });
  assert.deepEqual(JSON.parse(local.get('navak.device')), marker);
  assert.equal(session.size, 0);
  const tab = await import('../js/api.js?tab=other');
  t.mock.method(globalThis, 'fetch', async (path, opts) => {
    assert.equal(path, '/v1/device');
    assert.equal(opts.method, 'POST');
    assert.deepEqual(JSON.parse(opts.body), { id: 1, method: 'hello', params: {
      protocol_version: { major: 1, minor: 33 }, client_name: 'navak-phone', client_version: '0.1.0',
    } });
    checkOptions(opts, originProof);
    return welcome({ device_id: deviceId, name: 'Fixture', scopes: ['read'] });
  });
  assert.deepEqual(await tab.restoreDevice(), { ...marker, scopes: ['read'] });
  assert.deepEqual(JSON.parse(local.get('navak.device')), marker);
});

test('only an older GET-only engine triggers legacy device verification', async t => {
  device.save(marker);
  t.after(() => device.clear());
  const legacy = { device_id: deviceId, name: 'Fixture', scopes: ['read'] };
  const calls = [];
  let response;
  t.mock.method(globalThis, 'fetch', async (path, opts) => {
    assert.equal(path, '/v1/device');
    checkOptions(opts, originProof);
    calls.push(opts.method);
    return opts.method === 'GET' ? Response.json(legacy) : response;
  });
  response = new Response(null, { status: 404 });
  assert.deepEqual(await restoreDevice(), { ...marker, scopes: ['read'] });
  assert.deepEqual(calls.splice(0), ['POST', 'GET']);
  for (response of [new Response(null, { status: 422 }), welcome(legacy, { major: 2, minor: 0 })]) {
    await assert.rejects(restoreDevice(), { code: 'unsupported_version' });
    assert.deepEqual(calls.splice(0), ['POST']);
    assert.deepEqual(device.load(), marker);
  }
  response = Response.json({ id: 2, result: {} });
  await assert.rejects(restoreDevice(), { code: 'failed' });
  assert.deepEqual(calls, ['POST']);
});

test('a reload can use tab storage when localStorage is blocked', async t => {
  storage(t, 'localStorage', true);
  const session = storage(t, 'sessionStorage');
  device.save(marker);
  assert.deepEqual(JSON.parse(session.get('navak.device')), marker);
  const reload = await import('../js/api.js?tab=reloaded');
  assert.deepEqual(reload.device.load(), marker);
});

test('without either store the grant lasts only for the current page', async t => {
  storage(t, 'localStorage', true);
  storage(t, 'sessionStorage', true);
  device.save(marker);
  t.after(() => device.clear());
  assert.deepEqual(device.load(), marker);
  const reload = await import('../js/api.js?tab=private');
  assert.equal(reload.device.load(), null);
});

test('a delayed unauthorized bootstrap cannot remove a newer grant from another tab', async t => {
  storage(t, 'localStorage');
  storage(t, 'sessionStorage');
  device.save(marker);
  const next = { device_id: '34'.repeat(16), origin_proof: '65'.repeat(16), name: 'New' };
  let reply;
  t.mock.method(globalThis, 'fetch', (path, opts) => {
    assert.equal(path, '/v1/device');
    if (opts.headers['X-Navak-Device-Proof'] === originProof) {
      return new Promise(resolve => { reply = resolve; });
    }
    checkOptions(opts, next.origin_proof);
    return welcome({ device_id: next.device_id, name: next.name, scopes: [] });
  });
  const pending = restoreDevice();
  device.save(next);
  reply(new Response(null, { status: 401 }));
  assert.deepEqual(await pending, { ...next, scopes: [] });
  assert.deepEqual(device.load(), next);
});

test('failed checks keep the marker for retry; lost authorization clears it', async t => {
  storage(t, 'localStorage');
  storage(t, 'sessionStorage');
  device.save(marker);
  let status;
  t.mock.method(globalThis, 'fetch', async () => new Response(null, { status }));
  for (const [http, code] of [[503, 'unavailable'], [429, 'rate_limited'], [401, 'unauthorized']]) {
    status = http;
    await assert.rejects(restoreDevice(), { code });
    assert.deepEqual(device.load(), http === 401 ? null : marker);
  }
});

test('forget sends a same-origin JSON POST and only discards the proof after success', async t => {
  storage(t, 'localStorage');
  storage(t, 'sessionStorage');
  device.save(marker);
  let succeed = false;
  t.mock.method(globalThis, 'fetch', async (path, opts) => {
    assert.equal(path, '/v1/device/forget');
    assert.equal(opts.method, 'POST');
    assert.equal(opts.body, '{}');
    assert.equal(opts.headers['content-type'], 'application/json');
    checkOptions(opts, originProof);
    return succeed ? Response.json({}) : new Response(null, { status: 503 });
  });
  await assert.rejects(forgetDevice(marker), { code: 'unavailable' });
  assert.deepEqual(device.load(), marker);
  succeed = true;
  await forgetDevice(marker);
  assert.equal(device.load(), null);
});

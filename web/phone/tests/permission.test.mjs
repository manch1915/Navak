import assert from 'node:assert/strict';
import test from 'node:test';
import { allowPermissionOnce, confirmPermission, device, reviewPermission } from '../js/api.js';

const marker = { device_id: '01'.repeat(16), origin_proof: '02'.repeat(16), name: 'Fixture', scopes: ['approve'] };
const reference = 'ABCDabcd1234';
const raw = ['T'.repeat(60), '1797412800000', 'A'.repeat(43)].join('.');
const action = { ticket: raw, reference, label: "commandExecution" };
const review = { reference, confirmation: 'twice', ticket: 'r1.' + raw, tool: 'commandExecution',
  input: JSON.stringify({ command: ['echo', 'two words', ''], cwd: 'fixture' }, null, 2) };

function fixture(t) {
  device.save(marker);
  t.after(() => device.clear());
  return new AbortController().signal;
}

test('review and confirmation each accept only their own ticket and exact card', async t => {
  const signal = fixture(t);
  const steps = [];
  const replies = [review, { reference, ticket: 'a1.' + raw }, { allowed_once: true }];
  t.mock.method(globalThis, 'fetch', async (path, options) => {
    steps.push([path, JSON.parse(options.body)]);
    assert.equal(options.headers['X-Navak-Device-Proof'], marker.origin_proof);
    assert.equal(options.credentials, 'same-origin');
    assert.equal(options.signal, signal);
    return Response.json(replies.shift());
  });
  assert.deepEqual(await reviewPermission(marker, action, signal), review);
  assert.equal(await confirmPermission(marker, review, signal), 'a1.' + raw);
  await allowPermissionOnce(marker, 'a1.' + raw, signal);
  assert.deepEqual(steps, [
    ['/v1/permission/review', { ticket: raw }],
    ['/v1/permission/confirm', { ticket: 'r1.' + raw }],
    ['/v1/permission/allow-once', { ticket: 'a1.' + raw }],
  ]);
  for (const ticket of [raw, 'r1.' + raw, 'a1.invalid']) {
    await assert.rejects(allowPermissionOnce(marker, ticket, signal), { code: 'bad_request' });
  }
  await assert.rejects(confirmPermission(marker, { ...review, confirmation: 'once' }, signal), { code: 'bad_request' });
  await assert.rejects(reviewPermission({ ...marker, scopes: ['read', 'send'] }, action, signal), { code: 'forbidden' });
  assert.equal(steps.length, 3);
});

test('reviews require a complete readable input, matching reference and unambiguous action', async t => {
  const signal = fixture(t);
  let data;
  t.mock.method(globalThis, 'fetch', async () => Response.json(data));
  for (const wrong of [
    { reference: 'abcdABCD1234' }, { ticket: 'a1.' + raw }, { input: '' }, { input: '{' },
    { input: JSON.stringify('я'.repeat(33_000)) }, { input: '"unsafe\u202eorder"' },
    { tool: 'label\u200b' }, { tool: 'я'.repeat(49) }, { tool: 'fileChange' }, { confirmation: 'always' }, { another: 'private' },
  ]) {
    data = { ...review, ...wrong };
    await assert.rejects(reviewPermission(marker, action, signal), { code: 'unconfirmed' });
  }
  data = { ...review, confirmation: 'once', ticket: 'a1.' + raw };
  assert.deepEqual(await reviewPermission(marker, action, signal), data);
  data = { reference: 'abcdABCD1234', ticket: 'a1.' + raw };
  await assert.rejects(confirmPermission(marker, review, signal), { code: 'unconfirmed' });
});

test('a lost, stale or unconfirmed permission delivery never becomes a successful receipt', async t => {
  const signal = fixture(t);
  let status = 200;
  let data = { allowed_once: true, delivery: 'unconfirmed' };
  t.mock.method(globalThis, 'fetch', async () => Response.json(data, { status }));
  await assert.rejects(allowPermissionOnce(marker, 'a1.' + raw, signal), { code: 'allowed_delivery_unconfirmed' });
  for (const bad of [{}, { allowed_once: false }, { allowed_once: true, another: true }]) {
    data = bad;
    await assert.rejects(allowPermissionOnce(marker, 'a1.' + raw, signal), { code: 'unconfirmed' });
  }
  for (const [http, code] of [[202,'unconfirmed'],[409,'pending_changed'],[422,'review_on_computer'],[403,'forbidden']]) {
    status = http;
    await assert.rejects(allowPermissionOnce(marker, 'a1.' + raw, signal), { code });
  }
});

test('switching device while fetching a review discards the late reply', async t => {
  const signal = fixture(t);
  t.mock.method(globalThis, 'fetch', async () => {
    device.save({ ...marker, origin_proof: '03'.repeat(16) });
    return Response.json(review);
  });
  await assert.rejects(reviewPermission(marker, action, signal), { code: 'device_changed' });
});

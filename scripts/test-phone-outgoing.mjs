// Paired-device review with an intercepted sender and a disposable browser profile.
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { checkPhoneThemes, focused, installQueue, origin, reference, tabTo, ticket } from './phone-browser-fixture.mjs';

await checkPhoneThemes(async (context, theme, language) => {
  const ru = language === 'ru';
  const card = { kind: 'outbox', title: 'Fixture', at: Date.now(), action: { reference, ticket, label: 'message' } };
  const received = [];
  const text = 'fixture <message>\nsecond line';
  let localOnly = false;
  await installQueue(context, card, async (path, route) => {
    received.push(path);
    if (path === '/v1/outbox/review') {
      assert.deepEqual(route.request().postDataJSON(), { ticket });
      if (localOnly) return route.fulfill({ status: 422, json: {} });
      return route.fulfill({ json: { reference, recipient: 'Telegram 7 · bot 42', revision: 6, body: text, ticket: 'or1.' + ticket } });
    }
    if (path === '/v1/outbox/confirm') {
      assert.deepEqual(route.request().postDataJSON(), { ticket: 'or1.' + ticket });
      return route.fulfill({ json: { reference, ticket: 'oa1.' + ticket } });
    }
    assert.equal(path, '/v1/outbox/approve');
    assert.deepEqual(route.request().postDataJSON(), { ticket: 'oa1.' + ticket });
    return route.fulfill({ json: { approved: true } });
  });
  const page = await context.newPage();
  await page.goto(origin + '/?lang=' + language + '#/pending');
  const trigger = page.getByRole('button', { name: new RegExp(ru ? 'Проверить исходящее' : 'Review outgoing action') });
  const dialog = page.getByRole('dialog');
  const cancel = dialog.getByRole('button', { name: ru ? 'Отмена' : 'Cancel' });
  const send = dialog.getByRole('button', { name: ru ? 'Отправить' : 'Send', exact: true });
  const check = dialog.getByRole('checkbox');
  for (const finish of ['cancel','escape','send']) {
    await trigger.click();
    await check.waitFor();
    assert(await focused(cancel));
    assert(await send.isDisabled());
    assert.equal(await dialog.locator('pre').textContent(), text);
    assert.match(await dialog.locator('strong').textContent(), /Telegram 7 · bot 42.*6/);
    const box = await check.boundingBox();
    const x = box.x + box.width / 2, y = box.y + box.height / 2;
    await page.touchscreen.tap(x,y);
    await page.waitForFunction(() => !document.querySelector('dialog .btn.primary').disabled);
    const end = await send.boundingBox();
    assert(x < end.x || x > end.x + end.width || y < end.y || y > end.y + end.height);
    await page.touchscreen.tap(x,y);
    assert.equal(received.at(-1), '/v1/outbox/confirm');
    if (finish === 'cancel') await cancel.click();
    if (finish === 'escape') await page.keyboard.press('Escape');
    if (finish === 'send') {
      if (process.argv[4] && ru) await page.screenshot({ path: join(process.argv[4], 'outbox-' + theme + '.png') });
      await tabTo(page,send);
      await page.keyboard.press('Space');
    }
    await dialog.waitFor({ state: 'detached' });
    assert.deepEqual(received.splice(0), ['/v1/outbox/review','/v1/outbox/confirm', ...(finish === 'send' ? ['/v1/outbox/approve'] : [])]);
  }
  await page.getByText(ru ? 'Отправка одобрена.' : 'Approved for sending.').waitFor();
  localOnly = true;
  await trigger.click();
  await dialog.getByRole('status').filter({hasText: ru ? /компьютер/i : /computer/i}).waitFor();
  assert(await send.isHidden());
  await cancel.click();
  assert.deepEqual(received,['/v1/outbox/review']);
});

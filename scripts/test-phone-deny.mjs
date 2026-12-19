// Check the ordinary denial path using real keyboard events.
import assert from "node:assert/strict";
import { checkPhoneThemes, focused, installQueue, origin, reference, tabTo, ticket } from "./phone-browser-fixture.mjs";

const card = { kind: "outbox", title: "Release notes", at: Date.now(), action: { label: "", reference, ticket } };

await checkPhoneThemes(async (context, theme, language) => {
  const decisions = [];
  await installQueue(context, card, (path, route) => {
    assert.equal(path, "/v1/reject");
    decisions.push(route.request().postDataJSON());
    return route.fulfill({ status: 409, json: {} });
  });
  const page = await context.newPage();
  const nativeDialogs = [];
  page.on("dialog", async dialog => {
    nativeDialogs.push(dialog.type());
    await dialog.dismiss();
  });
  await page.goto(origin + "/?lang=" + language + "#/pending");
  const ru = language === "ru";
  const row = page.getByRole("button", { name: new RegExp((ru ? "Отклонить" : "Deny") + ".*" + reference) });
  await row.waitFor();
  await tabTo(page, row);
  const dialog = page.getByRole("dialog", { name: ru ? "Отклонить отправку?" : "Deny this outgoing action?" });
  const cancel = dialog.getByRole("button", { name: ru ? "Отмена" : "Cancel" });
  const deny = dialog.getByRole("button", { name: ru ? "Отклонить" : "Deny" });
  for (const key of ["Enter", "Escape"]) {
    await page.keyboard.press("Enter");
    assert.deepEqual(nativeDialogs, [], "The card must use the named confirmation dialog");
    await dialog.waitFor();
    assert(await focused(cancel), "Cancel must receive initial focus");
    const detail = await dialog.innerText();
    assert(detail.includes(card.title) && detail.includes(reference) && !detail.includes(ticket));
    await page.keyboard.press(key);
    await dialog.waitFor({ state: "detached" });
    assert(await focused(row), "Focus must return to the same card");
    assert.deepEqual(decisions, []);
  }

  await page.keyboard.press("Space");
  await dialog.waitFor();
  await page.keyboard.press("Tab");
  assert(await focused(deny));
  await page.keyboard.press("Shift+Tab");
  assert(await focused(cancel));
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await dialog.waitFor({ state: "detached" });
  await page.getByText(ru ? "Карточка устарела." : "This card has changed.", { exact: true }).waitFor();
  assert.deepEqual(decisions, [{ ticket }], "Only the explicitly selected denial is sent");
  console.log("PASS phone confirmation", theme, language);
});

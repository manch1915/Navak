// Exercise explicit one-time consent. Endpoints are local fixtures and do not run a command.
import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { checkPhoneThemes, focused, installQueue, origin, reference, tabTo, ticket } from "./phone-browser-fixture.mjs";

const card = { kind: "permission", title: "Build check", at: Date.now(), action: { label: "commandExecution", reference, ticket } };
const args = JSON.stringify({ command: ["echo", "two words", "", "<fixture>"], cwd: "Fixture folder", note: "a".repeat(1800) + " END" }, null, 2);

await checkPhoneThemes(async (context, theme, lang) => {
  const ru = lang === "ru";
  const calls = [];
  let mode = "twice";
  let reviewed, finishReview;
  await installQueue(context, card, async (path, route) => {
    const body = route.request().postDataJSON();
    calls.push(path.split("/").pop());
    if (path === "/v1/permission/review") {
      assert.deepEqual(body, { ticket });
      if (mode === "late") { reviewed(); await new Promise(resolve => { finishReview = resolve; }); }
      if (mode === "private") return route.fulfill({ status: 422, json: {} });
      const twice = mode === "twice" || mode === "stale";
      return route.fulfill({ json: { reference, input: args, tool: "commandExecution",
        confirmation: twice ? "twice" : "once", ticket: (twice ? "r1." : "a1.") + ticket } });
    }
    if (path === "/v1/permission/confirm") {
      assert.deepEqual(body, { ticket: "r1." + ticket });
      if (mode === "stale") return route.fulfill({ status: 409, json: {} });
      return route.fulfill({ json: { reference, ticket: "a1." + ticket } });
    }
    assert.equal(path, "/v1/permission/allow-once");
    assert.deepEqual(body, { ticket: "a1." + ticket });
    return route.fulfill({ json: { allowed_once: true } });
  });
  const page = await context.newPage();
  await page.goto(origin + "/?lang=" + lang + "#/pending");
  const trigger = page.getByRole("button", { name: new RegExp(ru ? "Проверить запрос" : "Review request") });
  const dialog = page.getByRole("dialog");
  const cancel = dialog.getByRole("button", { name: ru ? "Отмена" : "Cancel" });
  const allow = dialog.getByRole("button", { name: ru ? "Разрешить один раз" : "Allow once", exact: true });
  const check = dialog.getByRole("checkbox", { name: ru ? "Аргументы проверены" : "Arguments reviewed" });
  async function open() {
    await trigger.waitFor();
    await tabTo(page, trigger);
    await page.keyboard.press("Enter");
    await page.getByRole("dialog", { name: ru ? "Проверить запрос" : "Review request" }).waitFor();
    assert(await focused(cancel), "Review opens on Cancel");
  }
  async function arm() {
    await allow.waitFor();
    assert.equal(await dialog.locator("pre").textContent(), args);
    assert.equal(await dialog.locator("fixture").count(), 0);
    assert(await allow.isDisabled());
    await tabTo(page, check);
    await page.keyboard.press("Space");
    await page.getByRole("dialog", { name: ru ? "Разрешить один раз?" : "Allow once?" }).waitFor();
    assert(await allow.isEnabled() && await check.isChecked());
    assert(await focused(cancel), "A second Enter without moving focus must only cancel");
  }

  // A second trusted tap on the first control cannot authorize the final action.
  await open();
  await check.waitFor();
  const first = await check.locator("..").boundingBox();
  const x = first.x + first.width / 2, y = first.y + first.height / 2;
  await page.touchscreen.tap(x, y);
  await page.getByRole("dialog", { name: ru ? "Разрешить один раз?" : "Allow once?" }).waitFor();
  const last = await allow.boundingBox();
  assert(first.x + first.width <= last.x || last.x + last.width <= first.x ||
    first.y + first.height <= last.y || last.y + last.height <= first.y, "Confirmation targets overlap");
  await page.touchscreen.tap(x, y);
  assert(await dialog.isVisible() && await allow.isEnabled());
  assert.deepEqual(calls, ["review", "confirm"]);
  await page.keyboard.press("Escape");
  calls.length = 0;

  await open();
  await allow.waitFor();
  const preview = dialog.getByLabel(ru ? "Полные аргументы" : "Full arguments");
  await page.keyboard.press("Shift+Tab");
  assert(await focused(check));
  await page.keyboard.press("Shift+Tab");
  assert(await focused(preview), "The complete argument list must be accessible by keyboard");
  await page.keyboard.press("End");
  await page.waitForFunction(() => {
    const pre = document.querySelector("dialog pre");
    return pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 2;
  });
  await page.keyboard.press("Home");
  await tabTo(page, cancel);
  await arm();
  const colors = await allow.evaluate(button => {
    function luminance(color) {
      const rgb = color.match(/[\d.]+/g).slice(0, 3).map(value => Number(value) / 255)
        .map(value => value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4);
      return .2126 * rgb[0] + .7152 * rgb[1] + .0722 * rgb[2];
    }
    function contrast(a, b) {
      const x = luminance(a), y = luminance(b);
      return (Math.max(x, y) + .05) / (Math.min(x, y) + .05);
    }
    const btn = getComputedStyle(button), input = getComputedStyle(button.closest("dialog").querySelector("pre"));
    const focus = getComputedStyle(document.activeElement), panel = getComputedStyle(button.closest("dialog"));
    return { action: contrast(btn.color, btn.backgroundColor), input: contrast(input.color, input.backgroundColor),
      focus: contrast(focus.outlineColor, panel.backgroundColor), line: parseFloat(focus.outlineWidth) };
  });
  assert(colors.action >= 4.5 && colors.input >= 4.5 && colors.focus >= 3 && colors.line >= 2, JSON.stringify(colors));
  if (process.argv[4] && lang === "ru") {
    await mkdir(process.argv[4], { recursive: true });
    await page.screenshot({path: join(process.argv[4], "permission-" + theme + ".png")});
  }
  await page.keyboard.press("Enter");
  await dialog.waitFor({ state: "detached" });
  assert(await focused(trigger));
  assert.deepEqual(calls.splice(0), ["review", "confirm"]);

  await open();
  await arm();
  await tabTo(page, allow);
  const rect = await allow.boundingBox();
  assert(rect && rect.x >= 0 && rect.x + rect.width <= 321 && rect.y >= 0 && rect.y + rect.height <= 621);
  await page.keyboard.press("Space");
  await dialog.waitFor({ state: "detached" });
  await page.getByText(ru ? "Разрешено один раз." : "Allowed once.", { exact: true }).waitFor();
  assert.deepEqual(calls.splice(0), ["review", "confirm", "allow-once"]);

  mode = "once";
  await open();
  await allow.waitFor();
  await tabTo(page, allow);
  await page.keyboard.press("Space");
  await dialog.waitFor({ state: "detached" });
  await page.getByText(ru ? "Разрешено один раз." : "Allowed once.", { exact: true }).waitFor();
  assert.deepEqual(calls.splice(0), ["review", "allow-once"]);

  mode = "stale";
  await open();
  await check.waitFor();
  await tabTo(page, check);
  await page.keyboard.press("Space");
  await dialog.getByText(ru ? "Карточка устарела." : "This card has changed.").waitFor();
  assert(await focused(cancel));assert.equal(await dialog.locator("pre").textContent(), "");
  assert(!await allow.isVisible() && !await check.isVisible());
  await page.keyboard.press("Escape");
  assert.deepEqual(calls.splice(0), ["review", "confirm"]);

  mode = "private";
  await open();
  await dialog.getByText(ru ? "Ответить на этот вопрос можно только на компьютере." : "This question can only be answered on the computer.").waitFor();
  assert(!await allow.isVisible());
  await page.keyboard.press("Escape");
  assert.deepEqual(calls.splice(0), ["review"]);

  mode = "late";
  const pending = new Promise(resolve => { reviewed = resolve; });
  await open();
  await pending;
  await page.keyboard.press("Escape");
  await dialog.waitFor({ state: "detached" });
  finishReview();
  assert(await focused(trigger));
  assert.deepEqual(calls, ["review"]);
  console.log("PASS one-time review", theme, lang, JSON.stringify(colors));
});

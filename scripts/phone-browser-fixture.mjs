import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { extname, resolve } from "node:path";

export const origin = "http://127.0.0.1:18203";
export const reference = "ABCDabcd1234";
export const ticket = ["T".repeat(60), "1797412800000", "S".repeat(43)].join(".");
export const focused = target => target.evaluate(element => document.activeElement === element);
const phone = new URL("../web/phone/", import.meta.url);
const device = { device_id: "1".repeat(32), origin_proof: "2".repeat(32), name: "Fixture" };
const types = new Map([
  [".js", "text/javascript"], [".css", "text/css"], [".html", "text/html"],
  [".webmanifest", "application/manifest+json"], [".png", "image/png"], [".svg", "image/svg+xml"],
]);

// Serve the real web assets and a synthetic approval queue. The request never leaves the browser.
export async function installQueue(context, card, handleDecision) {
  await context.addInitScript(marker => localStorage.setItem("navak.device", JSON.stringify(marker)), device);
  await context.route("**/*", async route => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.origin !== origin) return route.abort();
    if (url.pathname === "/v1/device") {
      return route.fulfill({ json: { id: 1, result: {
        protocol_version: request.postDataJSON().params.protocol_version,
        device: { device_id: device.device_id, name: device.name, scopes: ["approve"] },
      } } });
    }
    if (url.pathname === "/v1/read") {
      assert.equal(request.headers()["x-navak-method"], "phone.pending");
      return route.fulfill({ json: { items: [card], next_cursor: null } });
    }
    if (url.pathname.startsWith("/v1/")) return handleDecision(url.pathname, route);
    const file = url.pathname === "/" ? "index.html" : url.pathname.slice(1);
    if (!/^(index\.html|app\.css|js\/(views\/)?[\w-]+\.js|manifest\.webmanifest|[\w-]+\.(png|svg))$/.test(file)) {
      return route.fulfill({ status: 404 });
    }
    return route.fulfill({ contentType: types.get(extname(file)), body: await readFile(new URL(file, phone)) });
  });
}

export async function tabTo(page, target) {
  for (let i = 0; i < 12 && !await focused(target); i++) await page.keyboard.press("Tab");
  assert(await focused(target), "The control must be reachable by keyboard");
}

export async function checkPhoneThemes(check) {
  const [executable, playwrightPath] = process.argv.slice(2);
  assert(executable, "Pass a Chromium executable and optionally the path to playwright-core");
  const require = createRequire(import.meta.url);
  const { chromium } = require(playwrightPath ? resolve(playwrightPath) : "playwright-core");
  const browser = await chromium.launch({ executablePath: resolve(executable), headless: true, chromiumSandbox: true,
    args: ["--window-position=-30000,-30000", "--disable-background-networking", "--disable-sync",
      "--disable-component-update", "--proxy-server=http://127.0.0.1:9", "--host-resolver-rules=MAP * ~NOTFOUND"] });
  try {
    for (const theme of ["dark", "light"]) {
      for (const language of ["ru", "en"]) {
        const context = await browser.newContext({ viewport: { width: 320, height: 620 },
          colorScheme: theme, locale: language, hasTouch: true, serviceWorkers: "block" });
        try { await check(context, theme, language); } finally { await context.close(); }
      }
    }
  } finally { await browser.close(); }
}

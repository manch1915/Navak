// Check the unpacked MV3 package without starting a browser or executing extension code.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash, createPublicKey } from "node:crypto";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const repo = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const dir = resolve(process.argv[2] ?? resolve(repo, "extension/chromium"));
const read = (path) => readFileSync(path, "utf8");
const json = (path) => JSON.parse(read(path));
const manifest = json(resolve(dir, "manifest.json"));
const host = read(resolve(repo, "crates/navak-browser-host/src/lib.rs"));

function resource(base, reference) {
  const path = resolve(base, reference);
  const name = relative(dir, path);
  assert(name && name !== ".." && !name.startsWith(".." + sep) && !isAbsolute(name), reference);
  assert(statSync(path).isFile(), `Missing package file: ${reference}`);
  return path;
}

function constant(source, pattern) {
  const match = source.match(pattern);
  assert(match, `Missing constant: ${pattern}`);
  return match[1];
}

assert.equal(manifest.manifest_version, 3);
assert.deepEqual([...manifest.permissions].sort(), ["alarms", "debugger", "nativeMessaging", "storage", "tabGroups", "tabs"]);
for (const field of ["host_permissions", "optional_permissions", "optional_host_permissions", "content_scripts", "externally_connectable", "web_accessible_resources"]) {
  assert(!(field in manifest), `Unexpected manifest field: ${field}`);
}
assert.equal(manifest.background.type, "module");
resource(dir, manifest.background.service_worker);
const popup = resource(dir, manifest.action.default_popup);
for (const icons of [manifest.icons, manifest.action.default_icon]) {
  assert(icons?.["16"] && icons?.["32"], "Both toolbar icon sizes are required");
  for (const [size, icon] of Object.entries(icons)) {
    const png = readFileSync(resource(dir, icon));
    assert.equal(png.subarray(0, 8).toString("hex"), "89504e470d0a1a0a", icon);
    assert.equal(png.readUInt32BE(16), Number(size), icon);
    assert.equal(png.readUInt32BE(20), Number(size), icon);
  }
}
assert.equal(manifest.commands["stop-agent"].global, true);
assert.equal(manifest.commands["stop-agent"].suggested_key.default, "Ctrl+Shift+9");

const key = Buffer.from(manifest.key, "base64");
assert.equal(key.toString("base64"), manifest.key, "Invalid manifest key encoding");
createPublicKey({ key, format: "der", type: "spki" });
const alphabet = "abcdefghijklmnop";
const id = createHash("sha256").update(key).digest("hex").slice(0, 32).replace(/./g, (c) => alphabet[parseInt(c, 16)]);
assert.equal(id, constant(host, /^pub const EXTENSION_ID: &str = "([^"]+)";/m), "Extension ID differs from native host");
const protocol = read(resource(dir, "protocol.js"));
for (const [js, rust] of [
  [/^export const PROTOCOL_VERSION = (\d+);/m, /^pub const PROTOCOL_VERSION: u32 = (\d+);/m],
  [/^export const HOST_NAME = "([^"]+)";/m, /^pub const HOST_NAME: &str = "([^"]+)";/m],
]) {
  assert.equal(constant(protocol, js), constant(host, rust), `Extension and host disagree: ${js}`);
}

const keys = new Set();
for (const [, key] of JSON.stringify(manifest).matchAll(/__MSG_(\w+)__/g)) keys.add(key);
const html = read(popup);
for (const [, path] of html.matchAll(/\s(?:src|href)=["']([^"'#]+)["']/gi)) resource(dirname(popup), path);
for (const [, key] of html.matchAll(/\sdata-i18n=["'](\w+)["']/g)) keys.add(key);

const scripts = readdirSync(dir, { recursive: true }).filter((name) => name.endsWith(".js"));
for (const name of scripts) {
  const path = resolve(dir, name);
  const source = read(path);
  try {
    execFileSync(process.execPath, ["--input-type=module", "--check"], { input: source });
  } catch (error) {
    throw new Error(`Invalid module: ${name}`, { cause: error });
  }
  for (const [, target] of source.matchAll(/\b(?:from\s+|import\s*(?:\(\s*)?)["']([^"']+)["']/g)) resource(dirname(path), target);
  for (const [, target] of source.matchAll(/\bgetURL\(["']([^"']+)["']\)/g)) resource(dir, target);
  for (const [, key] of source.matchAll(/\bmsg\(\s*["'](\w+)["']/g)) keys.add(key);
  for (const [, key] of source.matchAll(/["'](status[A-Z]\w*)["']/g)) keys.add(key);
}

assert.equal(manifest.default_locale, "en");
const locales = readdirSync(resolve(dir, "_locales"));
assert(locales.includes("ru"), "Missing Russian catalog");
const english = json(resource(dir, "_locales/en/messages.json"));
for (const locale of locales) {
  const catalog = json(resource(dir, `_locales/${locale}/messages.json`));
  assert.deepEqual(Object.keys(catalog).sort(), Object.keys(english).sort(), `Locale keys differ: ${locale}`);
  for (const key of keys) assert(catalog[key]?.message?.trim(), `Missing message: ${locale}/${key}`);
}
console.log(`OK: MV3 permissions, native host ID and protocol, ${scripts.length} JS modules, package references, locales ${locales.join(", ")}`);

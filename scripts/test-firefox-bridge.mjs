// Verify the Firefox package and protective Stop using isolated WebExtension events.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const root = new URL("../extension/firefox/", import.meta.url);
const read = (file) => readFileSync(new URL(file, root), "utf8");
const manifest = JSON.parse(read("manifest.json"));
const source = read("background.js");
const languages = Object.fromEntries(["en", "ru"].map((name) => [
  name, JSON.parse(read("_locales/" + name + "/messages.json")),
]));
assert.equal(manifest.manifest_version, 3);
assert.deepEqual(manifest.permissions.toSorted(), ["alarms", "nativeMessaging", "storage"]);
assert.deepEqual(manifest.background.scripts, ["background.js"]);
const nativeSource = readFileSync(new URL("../crates/navak-browser-host/src/lib.rs", import.meta.url), "utf8");
const nativeId = /^pub const FIREFOX_EXTENSION_ID: &str = "([^"]+)";/m.exec(nativeSource)?.[1];
assert.equal(nativeId, "{89e85fd0-3806-53cc-9572-139cd38d00b0}");
assert.equal(manifest.browser_specific_settings.gecko.id, nativeId);
assert.equal(manifest.commands["stop-agent"].suggested_key.default, "Ctrl+Shift+9");
for (const key of ["host_permissions", "optional_host_permissions", "content_scripts", "externally_connectable"]) {
  assert(!Object.hasOwn(manifest, key));
}
for (const [size, file] of Object.entries(manifest.icons)) {
  const png = readFileSync(new URL(file, root));
  assert.equal(png.subarray(0, 8).toString("hex"), "89504e470d0a1a0a");
  assert.equal(png.readUInt32BE(16), Number(size));
  assert.equal(png.readUInt32BE(20), Number(size));
}
function event() {
  const listeners = [];
  return { addListener(fn) { listeners.push(fn); }, fire(...args) { return Promise.all(listeners.map(fn => fn(...args))); } };
}
const tick = () => new Promise(resolve => setImmediate(resolve));
function deferred() {
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  return { resolve, promise };
}
async function fixture(language = "en", options = {}) {
  const ui = {};
  const ports = [];
  const saved = {...options.saved};
  const local = {
    get: options.get ?? (async () => ({...saved})),
    set: async value => Object.assign(saved, value),
  };
  const browser = {
    storage: {local},
    i18n: {getMessage: key => {const text = languages[language][key]?.message; assert(text); return text;}},
    action: {
      onClicked: event(),
      setTitle: async entry => { ui.title = entry.title; },
      setBadgeText: async entry => { ui.badge = entry.text; },
      setBadgeBackgroundColor: async entry => { ui.bg = entry.color; },
      setBadgeTextColor: async entry => { ui.fg = entry.color; },
    },
    alarms: {
      onAlarm: event(),
      create(name, info) { assert.equal(name, "navak-firefox-reconnect"); assert(info.periodInMinutes >= 1); },
    },
    commands: {onCommand: event()},
    runtime: {
      onInstalled: event(), onStartup: event(),
      getManifest: () => manifest,
      connectNative(name) {
        assert.equal(name, "dev.navak.browser");
        const connection = {
          sent: [], onMessage: event(), onDisconnect: event(),
          postMessage(message) { this.sent.push(structuredClone(message)); },
        };
        ports.push(connection);
        return connection;
      },
    },
  };
  vm.runInNewContext(source, {browser}, {filename: "firefox/background.js"});
  await tick();
  return {ui, ports, saved, local, browser};
}

function contrastWithWhite(color) {
  const rgb = color.slice(1).match(/../g).map(x => parseInt(x, 16) / 255)
    .map(x => x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4);
  return 1.05 / (0.05 + rgb[0]*0.2126 + rgb[1]*0.7152 + rgb[2]*0.0722);
}
for (const language of ["en", "ru"]) {
  const f = await fixture(language);
  const p = f.ports[0];
  assert.deepEqual(p.sent, [{type:"hello", proto:1, ext_version:manifest.version,
    browser:"firefox",capabilities:["protective_stop"],stopped:false}]);
  await f.browser.runtime.onStartup.fire();
  assert.equal(f.ports.length, 1);
  await p.onMessage.fire({type:"protective_stop",receipt:"before-status"});
  await p.onMessage.fire({type:"status",engine:"stop_only"});
  assert.equal(f.ui.title, languages[language].stop.message);
  await p.onMessage.fire({type:"protective_stop",receipt:""});
  assert.equal(p.sent.length, 1);
  await f.browser.commands.onCommand.fire("not-a-command");
  assert.equal(f.saved.stopped, undefined);
  const pending = deferred();
  f.local.set = async value => { await pending.promise; Object.assign(f.saved, value); };
  const active = f.browser.commands.onCommand.fire("stop-agent");
  assert.deepEqual(p.sent.at(-1), {type:"stop",scope:"all",reason:"owner"});
  pending.resolve();
  await active;
  assert.equal(f.saved.stopped, true);
  assert.equal(f.ui.title, languages[language].stopped.message);
  assert.equal(f.ui.badge, "■");
  assert.equal(f.ui.fg, "#ffffff");
  assert(contrastWithWhite(f.ui.bg) >= 4.5);
  await p.onMessage.fire({type:"protective_stop",receipt:"current"});
  assert.deepEqual(p.sent.at(-1), {type:"stop_applied",receipt:"current"});

  const restarted = await fixture(language, {saved:f.saved});
  assert.equal(restarted.ports[0].sent[0].stopped, true);
  await restarted.browser.action.onClicked.fire();
  assert.equal(restarted.ports[0].sent.at(-1).type, "stop");
}

{
  const f = await fixture();
  const first = f.ports[0];
  await first.onMessage.fire({type:"status",engine:"stop_only"});
  const pending = deferred();
  f.local.set = async () => pending.promise;
  const stopping = first.onMessage.fire({type:"protective_stop",receipt:"old-connection"});
  await tick();
  assert.equal(first.sent.length, 1);
  await first.onDisconnect.fire();
  await f.browser.alarms.onAlarm.fire({name:"navak-firefox-reconnect"});
  const second = f.ports[1];
  assert(second.sent[0].stopped);
  pending.resolve(); await stopping;
  assert.equal(second.sent.length, 1);
  await first.onMessage.fire({type:"status",engine:"stop_only"});
  await first.onDisconnect.fire();
  await second.onMessage.fire({type:"status",engine:"stop_only"});
  f.local.set = async () => { throw new Error("unavailable storage fixture"); };
  await second.onMessage.fire({type:"protective_stop",receipt:"not-saved"});
  assert.equal(second.sent.length, 1);
  f.local.set = async value => Object.assign(f.saved, value);
  await second.onMessage.fire({type:"protective_stop",receipt:"retry"});
  assert.equal(second.sent.at(-1).receipt, "retry");
}
{
  const load=deferred();
  const f=await fixture("ru",{get:()=>load.promise});
  const click=f.browser.action.onClicked.fire();
  load.resolve({stopped:false}); await click; await tick();
  assert.equal(f.ports[0].sent[0].stopped,true);
  assert.equal(f.ui.title,languages.ru.stopped.message);
  const quiet=await fixture("ru");
  await quiet.ports[0].onDisconnect.fire();
  assert.equal(quiet.ui.title,languages.ru.offline.message);
  assert(contrastWithWhite(quiet.ui.bg)>=4.5);
}
{
  const f = await fixture();
  const old = f.ports[0];
  old.postMessage = () => { throw new Error("closed native port fixture"); };
  await f.browser.action.onClicked.fire();
  assert.equal(f.saved.stopped, true);
  await f.browser.alarms.onAlarm.fire({name:"navak-firefox-reconnect"});
  assert.equal(f.ports.length, 2);
  assert.equal(f.ports[1].sent[0].stopped, true);
}
console.log("PASS Firefox package, RU/EN toolbar actions, keyboard Stop, persistence, retries and connection-bound receipts");

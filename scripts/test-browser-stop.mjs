// Exercise only protective frames against three binaries copied into a private installation.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createConnection } from "node:net";
import { createInterface } from "node:readline";
import { once } from "node:events";
import { copyFile, mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { randomUUID } from "node:crypto";

const firefoxId = "{89e85fd0-3806-53cc-9572-139cd38d00b0}";
const flags = new Set(process.argv.slice(3));
assert([...flags].every(flag => flag === "--firefox" || flag === "--require-ports" || flag === "--window"), "unknown test option");
const requirePorts = flags.has("--require-ports");
const withWindow = flags.has("--window");
const withFirefox = requirePorts || flags.has("--firefox");
let statusJson = false;
const build = resolve(process.argv[2]);
// Use the physical spelling for the installed host, including when TEMP uses a junction.
const root = await mkdtemp(join(await realpath(tmpdir()), "navak-stop-"));
const install = join(root, "bin");
const firefoxManifest = join(root,"Navak","browser","dev.navak.browser.firefox.json");
const id = randomUUID();
const env = { ...process.env, NAVAK_HOME: root, NAVAK_PIPE: "\\\\.\\pipe\\navak-stop-" + id,
  NAVAK_SECRET_PREFIX: "NavakTest/stop-" + id + "/", NAVAK_CODEX: join(root,"no-codex.exe"),
  NAVAK_AUTOSTART_VALUE: "NavakTest-" + id, NAVAK_TEST_OFFSCREEN: "1",
  PATH: process.env.SystemRoot + "\\System32", CODEX_HOME: join(root, "codex"),
  CLAUDE_CONFIG_DIR: join(root, "claude"), HOME: root, GIT_CONFIG_GLOBAL: 'NUL', GIT_CONFIG_NOSYSTEM: '1', USERPROFILE: root, APPDATA: root, LOCALAPPDATA: root };
const children = new Set();
function run(name, args) {
  const child = spawn(join(install, name + ".exe"), args, { env, cwd: root, windowsHide: true,
    stdio: ["pipe", "pipe", "pipe"] });
  children.add(child);
  child.once("close", () => children.delete(child));
  child.stderr.resume();
  return child;
}
async function cli(action, options = []) {
  const child = run("navak", ["--no-autostart", "browser", action, ...options]);
  let text = "";
  child.stdout.on("data", b => { text += b; });
  const [code] = await once(child, "close");
  return { code, text };
}
function host(stopped, firefox = false, receive = null) {
  const nativeArgs = firefox ? [firefoxManifest, firefoxId] : ["chrome-extension://fbgdepconpdgemkhmnlfjfadpbhelilk/"];
  const child = run("navak-browser-host", nativeArgs);
  const queue = [];
  let pending = Buffer.alloc(0);
  child.stdout.on("data", b => {
    pending = Buffer.concat([pending,b]);
    while (pending.length >= 4 && pending.length >= 4 + pending.readUInt32LE()) {
      const end = 4 + pending.readUInt32LE();
      const frame = JSON.parse(pending.subarray(4,end).toString());
      if (receive) receive(frame);
      else queue.push(frame);
      pending = pending.subarray(end);
    }
  });
  function send(message) {
    const body = Buffer.from(JSON.stringify(message)), header = Buffer.alloc(4);
    header.writeUInt32LE(body.length);
    child.stdin.write(Buffer.concat([header,body]));
  }
  if (stopped !== undefined) send({ type:"hello", proto:1, browser:firefox ? "firefox" : "chrome", stopped });
  return { child, send, async next(type, attempts = 120) {
    for (let i = 0; i < attempts && !queue.length; i++) await delay(50);
    const message = queue.shift();
    assert.equal(message?.type, type);
    return message;
  }};
}
async function expect(action, stopped, hosts, confirmed, code=0) {
  const result = await cli(action);
  assert.equal(result.code,code, result.text);
  assert.equal(result.text.trim(), "Stop requested: " + stopped + ". Native hosts: " + hosts + ". Confirmed: " + confirmed + ".");
}
async function expectPorts(families) {
  if (!statusJson) return;
  const reply = await cli("status", ["--json"]);
  assert.equal(reply.code, 0, reply.text);
  const state = JSON.parse(reply.text);
  assert.equal(state.hosts, families.length);
  if (state.ports === null && !requirePorts) return;
  assert(Array.isArray(state.ports), "this test requires IPC 1.76 port details");
  assert.deepEqual(state.ports.map(p => p.family).sort(), families.toSorted());
  for (const port of state.ports) assert.deepEqual(port.capabilities, ["stop"]);
}
async function checkForeignPeer() {
  const socket = createConnection(env.NAVAK_PIPE);
  socket.setTimeout(4000, () => socket.destroy(Error("foreign peer timeout")));
  const lines = createInterface({input: socket})[Symbol.asyncIterator]();
  async function call(id, method, params) {
    socket.write(JSON.stringify({id, method, params}) + "\n");
    return JSON.parse((await lines.next()).value);
  }
  try {
    await once(socket,"connect");
    const hello = await call(1,"hello",{client_name:"navak-browser-host",client_version:"fixture",protocol_version:{major:1,minor:71}});
    assert(hello.result);
    for (const [id,method,params] of [[2,"browser.stop",undefined],[3,"browser.host_state",{stopped:true,receipt:null}]]) {
      const response = await call(id,method,params);
      assert.equal(response.error.code,"forbidden");
    }
  } finally { socket.destroy(); }
}
async function boot() {
  const engine = run("navak-engine", ["--foreground"]);
  engine.stdout.resume();
  for (let i=0; i<80; i++) {
    if ((await cli("status")).code === 0) return engine;
    assert.equal(engine.exitCode,null,"engine exited");
    await delay(150);
  }
  throw Error("engine did not become ready");
}
async function closeBrowserPort(child) {
  const closed = once(child, "close");
  const deadline = setTimeout(() => child.kill(), 5000);
  try {
    child.stdin.end();
    const [code, signal] = await closed;
    assert.equal(signal, null, "timed out closing the native port");
    assert.equal(code, 0, "native host did not report a clean EOF");
  } finally {
    clearTimeout(deadline);
  }
}

async function close(child) {
  const closed = once(child,"close");
  child.kill();
  await closed;
}
async function checkFirefoxBackground() {
  const {readFile} = await import("node:fs/promises");
  const {runInNewContext} = await import("node:vm");
  const background = await readFile(new URL("../extension/firefox/background.js", import.meta.url), "utf8");
  const manifest = JSON.parse(await readFile(new URL("../extension/firefox/manifest.json", import.meta.url), "utf8"));
  const engine = await boot();
  const listeners = () => {
    const callbacks = [];
    return {addListener(fn) { callbacks.push(fn); }, fire(...args) { return Promise.all(callbacks.map(fn => fn(...args))); }};
  };
  const onMessage = listeners(), onDisconnect = listeners();
  let native;
  const storage = {};
  const ui = {};
  const browser = {
    runtime: {
      getManifest: () => manifest, onStartup: listeners(), onInstalled: listeners(),
      connectNative(name) {
        assert.equal(name, "dev.navak.browser");
        native = host(undefined, true, frame => onMessage.fire(frame));
        native.child.once("close", () => onDisconnect.fire());
        return {onMessage, onDisconnect, postMessage: native.send};
      },
    },
    i18n: {getMessage:key=>key},
    storage: {local:{get:async()=>({...storage}), set:async value=>Object.assign(storage,value)}},
    action: {onClicked:listeners(), setTitle:async ({title})=>{ui.title=title;},
      setBadgeText:async()=>{}, setBadgeBackgroundColor:async()=>{}, setBadgeTextColor:async()=>{}},
    alarms: {onAlarm:listeners(),create(){}}, commands:{onCommand:listeners()},
  };
  runInNewContext(background, {browser}, {filename:"firefox/background.js"});
  const deadline = Date.now() + 10_000;
  while (ui.title !== "stop") {
    assert(Date.now() < deadline, "Firefox extension did not receive the native stop_only status");
    assert(native === undefined || native.child.exitCode === null, "Firefox native host exited before connecting");
    await delay(30);
  }
  await expect("status",false,1,0);
  await expectPorts(["firefox"]);
  await expect("stop",true,1,1);
  assert.equal(storage.stopped,true);
  assert.equal(ui.title,"stopped");
  await closeBrowserPort(native.child);
  await expect("status",true,0,0);
  await expectPorts([]);
  await close(engine);
}

async function checkPaletteStop(theme) {
  const engine = await boot();
  const native = host(false);
  assert.equal((await native.next("status")).engine, "stop_only");
  await expect("status", false, 1, 0);
  const steps = "key:ctrl-k,type:>browser stop,until:hits=1,key:enter,expect:runs=1,expect:last=palette::stopbrowser,dump,quit";
  const app = run("navak-app", ["--offscreen", "--no-focus", "--no-engine-start", "--theme=" + theme, "--palette-act=" + steps]);
  const finished = once(app, "close");
  let report = "";
  app.stdout.on("data", chunk => { report += chunk; });
  const deadline = setTimeout(() => app.kill(), 60000);
  try {
    const challenge = await native.next("protective_stop", 1200);
    await expect("status", true, 1, 0);
    native.send({ type: "stop_applied", receipt: challenge.receipt });
    const [code, signal] = await finished;
    assert.equal(signal, null, "offscreen palette window timed out");
    assert.equal(code, 0, report);
    assert.match(report, /last=palette::stopbrowser/);
    assert.match(report, /PALETTE failed=0/);
    native.send({ type: "ping", id: "after-confirmation" });
    assert.equal((await native.next("pong")).id, "after-confirmation");
    await expect("status", true, 1, 1);
    await closeBrowserPort(native.child);
    await expect("status", true, 0, 0);
  } finally {
    clearTimeout(deadline);
  }
  await close(engine);
}
// A fresh latch lets the test observe the request itself through both native
// ports. Receiving its challenges means both hosts were in that Stop cohort.
async function checkDisconnectDuringStop() {
  const engine = await boot();
  const first = host(false);
  const second = host(false, withFirefox);
  await Promise.all([first.next("status"), second.next("status")]);
  await expect("status", false, 2, 0);
  if (withFirefox) await expectPorts(["chromium", "firefox"]);
  const stopping = cli("stop");
  const [challenge] = await Promise.all([
    first.next("protective_stop"),
    second.next("protective_stop"),
  ]);
  first.send({ type: "stop_applied", receipt: challenge.receipt });
  await close(second.child);
  const result = await stopping;
  assert.equal(result.code, 1, result.text);
  assert.equal(result.text.trim(), "Stop requested: true. Native hosts: 2. Confirmed: 1.");
  await expect("status", true, 1, 1);
  await closeBrowserPort(first.child);
  await close(engine);
}

try {
  await mkdir(install);
  const programs = ["navak", "navak-engine", "navak-browser-host"];
  if (withWindow) programs.push("navak-app");
  for (const name of programs) {
    await copyFile(join(build, name + ".exe"), join(install, name + ".exe"));
  }
  if (withFirefox) {
    const help = await cli("status", ["--help"]);
    assert.equal(help.code, 0, help.text);
    statusJson = help.text.includes("--json");
    if (requirePorts) assert(statusJson, "updated status command required");
    await mkdir(join(root,"Navak","browser"), {recursive:true});
    await writeFile(firefoxManifest, JSON.stringify({name:"dev.navak.browser",description:"Navak browser bridge",
      type:"stdio",path:join(install,"navak-browser-host.exe"),allowed_extensions:[firefoxId]}));
  }
  await mkdir(join(root,"config"));
  await mkdir(join(root,"history"));
  await writeFile(join(root,"config","config.toml"), [
    "schema_version = 4","[claude]", "path = 'no-claude.exe'", "[history]", "rescan_minutes = 0",
    "projects_dir = " + JSON.stringify(join(root, "history")), "[notifications]", "enabled = false",
    "[tray]", "enabled = false", "[search]", "enabled = false",
  ].join("\n"));
  if (withWindow) {
    for (const theme of ["dark", "light"]) await checkPaletteStop(theme);
    console.log("PASS: Enter in both offscreen palettes stopped the authenticated browser host");
  }
  if (withFirefox) await checkFirefoxBackground();
  await checkDisconnectDuringStop();
  const engine = await boot();
  await checkForeignPeer();
  await expect("status",false,0,0);
  const first = host(false);
  assert.equal((await first.next("status")).engine,"stop_only");
  const stopping = cli("stop");
  const challenge = (await first.next("protective_stop")).receipt;
  await expect("status",true,1,0);
  first.send({type:"stop_applied",receipt:challenge});
  const firstResult = await stopping;
  assert.equal(firstResult.code,0);
  assert(firstResult.text.includes("Native hosts: 1. Confirmed: 1."));
  await expect("stop",true,1,1);
  const second = host(false, withFirefox);
  await second.next("status");
  const replacement = (await second.next("protective_stop")).receipt;
  assert.notEqual(replacement,challenge);
  second.send({type:"resume",by:"owner"});
  second.send({type:"stop_applied",receipt:challenge});
  await expect("stop",true,2,1,1);
  await close(second.child);
  await expect("status",true,1,1);
  await closeBrowserPort(first.child);
  await expect("stop",true,0,0);
  const saved = host(true, withFirefox);
  await saved.next("status");
  await saved.next("protective_stop");
  await close(engine);
  assert.equal((await saved.next("status")).engine,"unavailable");
  assert.notEqual((await cli("status")).code,0);
  console.log("PASS: authenticated hosts, stop during wait, current receipts, repeat, disconnect and zero");
  if (withFirefox) console.log("PASS: Chromium and Firefox native arguments in the same Stop cohort");
  if (requirePorts) console.log("PASS: IPC 1.76 enumerated the current native port families and capabilities");
} finally {
  await Promise.all([...children].map(close));
  assert.equal(await realpath(root), root, "test installation moved during the run");
  await rm(root,{recursive:true,force:true,maxRetries:3});
}

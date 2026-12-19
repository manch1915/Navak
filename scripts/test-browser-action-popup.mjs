// node scripts/test-browser-action-popup.mjs <Chromium for testing> [playwright-core directory]
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const [executable, playwrightPath] = process.argv.slice(2);
assert(executable, "Pass a local Chromium executable that supports unpacked extensions");
const require = createRequire(import.meta.url);
const { chromium } = require(playwrightPath ? resolve(playwrightPath) : "playwright-core");
const ticket = {id:randomUUID(), code:"00742361"};
const root = await mkdtemp(join(tmpdir(), "navak-action-popup-"));
const extension = join(root, "extension");

// This runs on both a genuine action popup and the ordinary-tab control.
async function observePopup(code) {
  if (await chrome.tabs.getCurrent()) return;
  let busy = false;
  const timer = setInterval(async () => {
    if (busy) return;
    busy = true;
    try {
      const button = document.getElementById("resume");
      const state = await chrome.runtime.sendMessage({kind:"status"});
      if (!state.stopped || state.resumeCode !== code || !state.resumeDecision ||
          button.disabled || button.dataset.decision !== state.resumeDecision ||
          document.getElementById("pairCode").textContent !== code) return;
      const [context] = await chrome.runtime.getContexts({contextTypes:["POPUP"], documentUrls:[location.href]});
      if (!context?.documentId) return;
      clearInterval(timer);
      const view = {document:context.documentId, decision:state.resumeDecision};
      const {first} = await chrome.storage.session.get("first");
      if (!first) {
        await chrome.storage.session.set({first:view});
        window.close();
      } else {
        const stale = await chrome.runtime.sendMessage({kind:"resume", stopId:state.stopId, resumeDecision:first.decision});
        if (stale.resumeDecision !== view.decision) throw Error("Closed document confirmed");
        button.click();
        await chrome.storage.session.set({second:view});
      }
    } catch (error) {
      await chrome.storage.session.set({fixtureError:String(error)});
    } finally {
      busy = false;
    }
  }, 100);
}

async function until(read, label) {
  const deadline = Date.now()+20000;
  do {
    const value = await read();
    if (value) return value;
    await delay(80);
  } while (Date.now()<deadline);
  throw Error("Timed out waiting for "+label);
}

let browser;
try {
  await cp(fileURLToPath(new URL("../extension/chromium/",import.meta.url)), extension, {recursive:true});
  const file = name => join(extension,name);
  const manifest = JSON.parse(await readFile(file("manifest.json"),"utf8"));
  // No registered native host can be launched by the disposable package.
  manifest.permissions = manifest.permissions.filter(p=>p!=="nativeMessaging");
  manifest.background.service_worker = "test-worker.js";
  await writeFile(file("manifest.json"),JSON.stringify(manifest));
  await writeFile(file("test-worker.js"), 'import "./test-port.js";\nimport "./background.js";\n');
  await writeFile(file("test-port.js"), `
    globalThis.sent = [];
    const port = {
      onMessage:{addListener(fn){globalThis.deliver=fn;}},
      onDisconnect:{addListener(){}}, disconnect(){},
      postMessage(message){sent.push(message);}
    };
    Object.defineProperty(chrome.runtime,"connectNative",{value:()=>port});`);
  const html = await readFile(file("popup.html"), "utf8");
  await writeFile(file("popup.html"),html.replace("</body>",'<script src="test-popup.js"></script></body>'));
  await writeFile(file("test-popup.js"),`(${observePopup})(${JSON.stringify(ticket.code)});`);
  const env = {...process.env};
  for(const name of ["HOME","USERPROFILE","APPDATA","LOCALAPPDATA","TEMP","TMP","XDG_CONFIG_HOME","XDG_CACHE_HOME"]) {
    env[name]=join(root,name);
    await mkdir(env[name]);
  }
  browser = await chromium.launchPersistentContext(join(root,"profile"),{
    executablePath:resolve(executable), headless:true, chromiumSandbox:true,env,
    ignoreDefaultArgs:["--disable-extensions"],
    args:["--load-extension="+extension,"--disable-extensions-except="+extension,
          "--disable-background-networking","--disable-sync","--disable-component-update",
          "--host-resolver-rules=MAP * ~NOTFOUND","--proxy-server=127.0.0.1:1"],
  });
  const worker = browser.serviceWorkers()[0] ?? await browser.waitForEvent("serviceworker",{timeout:30000});
  await until(()=>worker.evaluate(()=>globalThis.sent?.some(m=>m.type==="hello")),"worker hello");
  await worker.evaluate(async ticket=>{
    await deliver({type:"welcome",proto:1,native_pairing:true,native_tabs:true,native_resume:true});
    await deliver({type:"protective_stop",receipt:"test-stop"});
    await deliver({type:"native_resume_offer",ticket});
  }, ticket);
  assert(await worker.evaluate(()=>sent.some(m=>m.type==="stop_applied")));
  const tab = await browser.newPage();
  await tab.goto(await worker.evaluate(()=>chrome.runtime.getURL("popup.html")));
  const control = await until(()=>tab.evaluate(()=>chrome.runtime.sendMessage({kind:"status"}))
    .then(s=>s?.stopped && s).catch(()=>false),"ordinary tab state");
  assert(!control.resumeDecision && !control.resumeCode);
  await tab.goto("about:blank");
  await tab.bringToFront();
  const readView = key => worker.evaluate(async key=>{
    const state = await chrome.storage.session.get([key,"fixtureError"]);
    if(state.fixtureError) throw Error(state.fixtureError);
    return state[key];
  },key);
  await worker.evaluate(()=>chrome.action.openPopup());
  const first = await until(()=>readView("first"),"first action popup");
  await until(()=>worker.evaluate(async()=>!(await chrome.runtime.getContexts({contextTypes:["POPUP"]})).length),"popup close");
  await worker.evaluate(()=>chrome.action.openPopup());
  const second = await until(()=>readView("second"),"replacement action popup");
  assert.notEqual(second.document,first.document);
  assert.notEqual(second.decision,first.decision);
  const confirmations = await until(()=>worker.evaluate(()=>{
    const frames=sent.filter(m=>m.type==="native_resume_confirm");
    return frames.length && frames;
  }),"native confirmation");
  assert.deepEqual(confirmations,[{type:"native_resume_confirm",ticket}]);
  console.log("PASS genuine action popup, ordinary tab denied, closed document retired, one fresh confirmation");
} finally {
  try { await browser?.close(); }
  finally { await rm(root,{recursive:true,force:true,maxRetries:5,retryDelay:200}); }
}

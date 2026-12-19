// Render the packaged popup as a local document with a synthetic runtime.
// Usage: node scripts/test-browser-popup.mjs <Chromium executable>
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const read = name => readFileSync(new URL("../extension/chromium/" + name, import.meta.url), "utf8");
const html = read("popup.html").replace('<link rel="stylesheet" href="popup.css" />',
  () => `<style>${read("popup.css")}</style>`);
const popup = read("popup.js");
const browser = process.argv[2];
assert(browser, "Pass the path to a local Chromium executable");

// Runs inside the local document alongside the popup module.
async function checkPopup(locale, dark, catalog) {
  const element = id => document.getElementById(id);
  const check = (ok, what) => { if (!ok) throw new Error(what); };
  const tick = () => new Promise(resolve => setTimeout(resolve, 0));
  await tick();
  check(document.documentElement.lang === locale, "locale");
  check(matchMedia("(prefers-color-scheme: dark)").matches === dark, "theme");
  const heading = element("status");
  const stop = element("stop");
  const named = (id, key) => check(element(id).textContent.includes(catalog[key].message), key);
  named("stop","stopButton");
  named("resume","resumeButton");
  check(element("reconnect").getAttribute("aria-label") === catalog.reconnectButton.message, "reconnect name");
  check(element("shortcut").textContent === "Ctrl+Shift+9", "shortcut");
  check(!stop.hidden && !stop.disabled && stop.tabIndex === 0, "focusable Stop");
  stop.focus();
  check(document.activeElement === stop, "Stop focus");
  stop.click();
  await tick();
  check(document.activeElement === heading && heading.matches(":focus-visible"), "stopped focus");
  const style = getComputedStyle(heading);
  check(parseFloat(style.outlineWidth) >= 2, "focus ring");
  const luminance = rgb => {
    const [r,g,b] = rgb.match(/\d+/g).slice(0,3).map(n => {
      const v = Number(n)/255;
      return v <= 0.04045 ? v/12.92 : ((v+0.055)/1.055)**2.4;
    });
    return 0.2126*r + 0.7152*g + 0.0722*b;
  };
  const contrast = (a,b) => {
    const [low,high] = [luminance(a),luminance(b)].sort((x,y) => x-y);
    return (high+0.05)/(low+0.05);
  };
  check(contrast(style.outlineColor,getComputedStyle(document.body).backgroundColor) >= 3,"focus contrast");
  const resume = element("resume");
  check(!resume.hidden && !resume.disabled && resume.tabIndex === 0, "focusable Resume");
  const button = getComputedStyle(resume);
  check(contrast(button.color,button.backgroundColor) >= 4.5, "button contrast");
  resume.focus();
  check(document.activeElement === resume,"Resume focus");
  resume.click();
  await tick();
  check(!stop.hidden && document.activeElement === heading,"resumed focus");

  const offer = {engine:"connected", stopped:false, paired:false, pairCode:"627491", owned:0};
  render({...offer, pairId:"first"});
  const earlier = element("pairAllow");
  earlier.focus();
  render({...offer, pairId:"second"});
  const current = element("pairAllow");
  check(earlier !== current && document.activeElement === heading, "focus after offer replacement");
  earlier.click();
  await tick();
  check(decisions.length === 0, "retired pairing control");
  render({...offer, pairId:"second"});
  check(element("pairAllow") === current, "current pairing control is stable");
  current.focus();
  current.click();
  await tick();
  check(decisions.length === 1 && decisions[0].pairId === "second" && decisions[0].code === offer.pairCode,
    "confirmed displayed offer");

  render({engine:"connected", stopped:true, stopId:"earlier", owned:0});
  const earlierResume = element("resume");
  earlierResume.focus();
  render({engine:"connected", stopped:true, stopId:"latest", owned:0});
  earlierResume.click();
  await tick();
  check(resumptions.length === 1 && document.activeElement === heading, "retired Resume control");
  const latestResume = element("resume");
  latestResume.click();
  await tick();
  check(resumptions.at(-1) === "latest", "current Resume control");

  const native = {engine:"connected",stopped:true,owned:0,stopId:"local-stop",resumeCode:"00234567",resumeDecision:"first-doc"};
  render(native);
  const firstNative = element("resume");
  check(!element("pair").hidden && element("pairCode").textContent === native.resumeCode, "native Resume displays the offered code");
  check(element("pairAllow").hidden && !firstNative.disabled, "one native Resume decision");
  named("resume","resumePairButton");
  check(firstNative.getAttribute("aria-describedby") === "pairCode pairHint", "native Resume describes the visible code");
  firstNative.focus();
  render({...native,resumeDecision:"second-doc"});
  firstNative.click();
  await tick();
  check(document.activeElement === heading && nativeDecisions.length === 0,"replaced native Resume cannot confirm");
  element("resume").click();
  await tick();
  check(nativeDecisions.length === 1 && nativeDecisions[0] === "second-doc","current native decision sent once");
  render({...native,stopId:null,resumeDecision:null});
  check(element("resume").disabled && !element("pair").hidden,"code remains available for desktop confirmation");
}

const scratch = mkdtempSync(join(tmpdir(),"navak-popup-"));
try {
  const frames = [];
  for (const locale of ["en","ru"]) {
    const messages = read(`_locales/${locale}/messages.json`);
    for (const dark of [false,true]) {
      const fixture = `<script type="module">
        const catalog = ${messages};
        let stopped = false;
        const decisions = [], resumptions = [], nativeDecisions = [];
        globalThis.chrome = {
          i18n:{ getUILanguage:() => "${locale}", getMessage:k => catalog[k].message },
          commands:{ getAll:async () => [{name:"stop-agent",shortcut:"Ctrl+Shift+9"}] },
          runtime:{ sendMessage:async ({kind,stopId,code,pairId,resumeDecision}) => {
            if (kind === "pairAllow") decisions.push({code,pairId});
            if (kind === "resume") resumptions.push(stopId);
            if (kind === "resume" && resumeDecision) nativeDecisions.push(resumeDecision);
            if (kind === "stop") stopped = true;
            if (kind === "resume" && stopId === "fixture") stopped = false;
            return {engine:"connected",stopped,stopId:stopped ? "fixture" : null,owned:0};
          } },
        };
        ${popup}
        try {
          await (${checkPopup})("${locale}",${dark},catalog);
          parent.finished("passed");
        } catch (error) { parent.finished(error.message); }
      </script>`;
      frames.push({scheme:dark ? "dark" : "light", locale,
        html:html.replace('<script type="module" src="popup.js"></script>',() => fixture)});
    }
  }
  // An embedded document inherits prefers-color-scheme from its embedding
  // element. This exercises the real media query independently of the OS theme.
  const file = join(scratch,"fixture.html");
  writeFileSync(file,`<!doctype html><body><script>
    const frames = ${JSON.stringify(frames).replaceAll("<","\\u003c")};
    let frame, current;
    function next() {
      current = frames.shift();
      if (!current) return;
      frame = document.createElement("iframe");
      frame.style.colorScheme = current.scheme;
      frame.srcdoc = current.html;
      document.body.append(frame);
    }
    window.finished = result => {
      const item = document.createElement("output");
      item.textContent = current.locale+" "+current.scheme+" "+result;
      document.body.append(item);
      frame.remove();
      next();
    };
    next();
  </script></body>`);
  const run = spawnSync(browser, [
        "--headless","--disable-gpu","--disable-extensions","--disable-background-networking",
        "--disable-sync","--disable-component-update","--no-first-run","--no-default-browser-check",
        "--host-resolver-rules=MAP * ~NOTFOUND","--proxy-server=127.0.0.1:1",
        `--user-data-dir=${join(scratch,"profile")}`,
        "--virtual-time-budget=1000","--dump-dom",pathToFileURL(file).href,
      ],{encoding:"utf8",windowsHide:true,timeout:90000,stdio:["ignore","pipe","ignore"]});
  if (run.error) throw new Error(run.error.message);
  assert.equal(run.status,0,"headless browser exit");
  const results = Array.from(run.stdout.matchAll(/<output>([^<]+)<\/output>/g),m => m[1]);
  assert.deepEqual(results,frames.map(({locale,scheme}) => `${locale} ${scheme} passed`));
  console.log("PASS: " + results.join(", ") + " (popup names, shortcut, focus and contrast)");
} finally {
  rmSync(scratch,{recursive:true,force:true,maxRetries:5,retryDelay:200});
}

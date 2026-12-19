// Offline protocol checks: no browser, native host or engine is started.
import assert from "node:assert/strict";
import { mock } from "node:test";
import { cpSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { COMMAND_DELIVERY, COMMAND_PARTS, CommandParts, RECONNECT_ALARM } from "../extension/chromium/protocol.js";

const bytesPerPart = 512 * 1024;
const cmd = { type:"cmd", id:"request-7", session:"demo", method:"navak.listTabs",
  params: { text:"界🪁".repeat(Math.ceil(5 * 1024 * 1024 / 7)) } };
function fragment(message, transfer) {
  const bytes = Buffer.from(JSON.stringify(message));
  return Array.from({length: Math.ceil(bytes.length / bytesPerPart)}, (_, index) => ({
    type:"cmd_part", transfer, id:message.id, index, total:bytes.length,
    data:bytes.subarray(index*bytesPerPart, (index+1)*bytesPerPart).toString("base64"),
  }));
}
const parts = fragment(cmd, 1);
const assemble = new CommandParts();
let complete;
for (const part of parts) {
  assert(Buffer.byteLength(JSON.stringify(part)) <= 1024*1024);
  complete = assemble.push(part);
}
assert.deepEqual(complete, cmd);
assert.throws(() => assemble.push(parts[0]));
for (const mutate of [p => ({...p,index:1}), p => ({...p,total:8*1024*1024+1}),
  p => ({...p,data:"AAAA"}), p => ({...p,id:"x".repeat(129)})]) {
  assert.throws(() => new CommandParts().push(mutate(parts[0])));
}
const broken = new CommandParts();
assert.equal(broken.push(parts[0]), null);
assert.throws(() => broken.push(parts[0]));
assert.throws(() => broken.push(parts[1]));
const interrupted = new CommandParts();
assert.equal(interrupted.push(parts[0]), null);
interrupted.discard();
assert.throws(() => interrupted.push(parts[1]));
{
  const timers = globalThis.setTimeout;
  let timeout, expired;
  try {
    globalThis.setTimeout = fn => { timeout = fn; return null; };
    const stalled = new CommandParts(id => { expired = id; });
    stalled.push(parts[0]);
    timeout();
    assert.equal(expired, cmd.id);
    assert.throws(() => stalled.push(parts[1]));
  } finally {
    globalThis.setTimeout = timers;
  }
}
{
  const originalTimer = globalThis.setTimeout;
  let timeout;
  try {
    globalThis.setTimeout = fn => { timeout = fn; return null; };
    const expired = [];
    const stream = new CommandParts(id => expired.push(id));
    const header = {transfer:1, id:"B".repeat(22), total:64};
    assert(!stream.beginDelivery({...header,total:8*1024*1024+1}));
    assert(!stream.beginDelivery({...header,id:"invalid"}));
    assert(stream.beginDelivery(header));
    timeout();
    assert.deepEqual(expired,[header.id]);
    assert(!stream.beginDelivery(header));
    assert.equal(stream.push({transfer:1},true),null);
  } finally {
    globalThis.setTimeout = originalTimer;
  }
}
for (const invalid of [{...cmd,type:"stop"},{...cmd,method:""},{...cmd,type:"event"}]) {
  const stream = new CommandParts();
  assert.throws(() => fragment(invalid,1).forEach(p => stream.push(p)));
}

function event() {
  const handlers = [];
  return {addListener: f => handlers.push(f), fire: async (...args) => {
    for (const handler of handlers) await handler(...args);
  }};
}
function newPort() {
  return {sent:[], onMessage:event(), onDisconnect:event(), postMessage(m) {this.sent.push(m);}};
}
const ports = [];
const badgeTexts = [];
const badgeColors = {text:null, background:null};
const groupTitles = [];
function fixture(storage) {
  return {
    runtime:{id:"test-extension", getURL:name => `chrome-extension://test-extension/${name}`,
      getContexts:async ({contextTypes,documentUrls}) => {
        assert.deepEqual(contextTypes,["POPUP"]);
        return [{contextType:"POPUP", documentUrl:documentUrls[0], documentId:"current-popup"}];
      },
      connectNative:() => { const p=newPort(); ports.push(p); return p; }, getManifest:()=>({version:"1"}),
      onStartup:event(),onInstalled:event(),onMessage:event()},
    debugger:{onEvent:event(),onDetach:event()}, tabs:{onRemoved:event(),onUpdated:event(),
      create:async()=>({id:41}),group:async()=>11,get:async id=>({id,groupId:11,url:"about:blank"})},
    tabGroups:{onRemoved:event(),update:async(_id,group)=>groupTitles.push(group.title)},
    commands:{onCommand:event()}, alarms:{create:async()=>{},onAlarm:event()},
    i18n:{getMessage:k=>k}, action:{setBadgeText:({text})=>badgeTexts.push(text),
      setBadgeTextColor:({color})=>{badgeColors.text=color;},
      setBadgeBackgroundColor:({color})=>{badgeColors.background=color;},setTitle(){}},
    storage:{session:storage},
  };
}
const storage = { get:async()=>({}), set:async()=>{} };
globalThis.chrome = fixture(storage);
const popup = (kind, extra, sender = {}) => new Promise((resolve, reject) => {
  chrome.runtime.onMessage.fire({kind, ...extra}, {
    id:chrome.runtime.id, url:chrome.runtime.getURL("popup.html"), documentId:"current-popup", ...sender,
  }, resolve).catch(reject);
});
async function ownerResume() {
  return popup("resume", {stopId:(await popup("status")).stopId});
}
await import("../extension/chromium/background.js");
await chrome.runtime.onStartup.fire();
const [port] = ports;
assert.deepEqual(port.sent[0].capabilities,[COMMAND_PARTS,COMMAND_DELIVERY,"owner_pair_v1","native_tabs_v1","owner_resume_v1"]);
const send = (p,m) => p.onMessage.fire(m);
const results = p => p.sent.filter(m => m.type === "res");
async function deliver(p,frames) { for (const frame of frames) await send(p,frame); }
async function checkPairDecision(port) {
  const code = "627491";
  const confirms = () => port.sent.filter(frame => frame.type === "pair_confirm");
  await send(port, {type:"welcome", proto:1, paired:false});
  await send(port, {type:"pair", code});
  const first = await popup("status");
  await send(port, {type:"welcome", proto:1, paired:false});
  await send(port, {type:"pair", code});
  const second = await popup("status");
  await popup("pairAllow", {code, pairId:first.pairId});
  assert.equal(confirms().length, 0, "the retired pairing offer accepted a decision");
  assert.equal(typeof second.pairId, "string");
  assert.notEqual(first.pairId, second.pairId);
  await popup("pairAllow", {code, pairId:second.pairId});
  await popup("pairAllow", {code, pairId:second.pairId});
  assert.deepEqual(confirms(), [{type:"pair_confirm", code}]);
  assert.equal((await popup("status")).pairId, null);
}
async function checkRegisteredNativePair(port) {
  const code = "44216972", offer = "11aa2233-1234-4231-ab12-123456789010";
  await send(port,{type:"welcome",proto:1,paired:false,native_pairing:true});
  await send(port,{type:"pair",code,offer});
  const shown = await popup("status");
  const before = port.sent.filter(f=>f.type==="pair_confirm").length;
  await popup("pairAllow",{code,pairId:shown.pairId});
  assert.deepEqual(port.sent.filter(f=>f.type==="pair_confirm").slice(before), [{type:"pair_confirm",code,offer}]);
  await send(port,{type:"paired"});
  await send(port,{type:"protective_stop",receipt:"native-pair-stop"});
  assert(port.sent.some(f=>f.type==="stop_applied"&&f.receipt==="native-pair-stop"));
  assert.equal((await popup("status")).stopId,null);
}
await checkPairDecision(port);
async function checkTabOwnership(port) {
  let nextTab = 41, nextGroup = 11, nextRequest = 0;
  chrome.tabs.create = async () => ({id:nextTab++});
  const membership = new Map();
  chrome.tabs.group = async ({groupId = nextGroup++, tabIds:[tab]}) => {
    membership.set(tab, groupId);
    return groupId;
  };
  chrome.tabs.get = async id => ({id, groupId:membership.get(id), url:"about:blank"});
  chrome.tabs.remove = id => chrome.tabs.onRemoved.fire(id);
  chrome.debugger.attach = chrome.debugger.detach = async () => {};
  const layout = "Page.getLayoutMetrics";
  chrome.debugger.sendCommand = async ({tabId}) => ({tabId});
  async function request(session, method, tab) {
    const id = ++nextRequest;
    await send(port, {type:"cmd", id, session, method, tab});
    const replies = results(port).filter(reply => reply.id === id);
    assert.equal(replies.length, 1);
    return replies[0];
  }
  function holdNext(api, method) {
    const original = api[method];
    const entered = Promise.withResolvers(), finish = Promise.withResolvers();
    api[method] = async (...args) => {
      api[method] = original;
      entered.resolve();
      await finish.promise;
      return original(...args);
    };
    return {entered:entered.promise, finish:finish.resolve};
  }

  await send(port, {type:"welcome", proto:1, paired:true});
  const tab = (await request("alpha", "navak.openTab")).result.tab;
  const sibling = (await request("alpha", "navak.openTab")).result.tab;
  await request("beta", "navak.openTab");
  const move = (groupId, id = tab) => {
    membership.set(id,groupId);
    return chrome.tabs.onUpdated.fire(id, {groupId});
  };
  const pending = holdNext(chrome.debugger, "sendCommand");
  const oldRead = request("alpha", layout, tab);
  const oldReadId = nextRequest;
  await pending.entered;
  const siblingCall = holdNext(chrome.debugger, "sendCommand");
  const otherRead = request("alpha", layout, sibling);
  await siblingCall.entered;
  const lookup = holdNext(chrome.tabs, "get");
  const oldList = request("alpha", "navak.listTabs");
  await lookup.entered;
  const firstEvent = port.sent.length;
  const disconnect = holdNext(chrome.debugger, "detach");
  const away = move(12);
  await disconnect.entered;
  assert.equal(results(port).find(reply => reply.id === oldReadId)?.error?.code, "tab_not_owned");
  const back = move(11);
  siblingCall.finish();
  assert.deepEqual((await otherRead).result, {tabId:sibling});
  disconnect.finish();
  await Promise.all([away, back]);
  assert.deepEqual(port.sent.slice(firstEvent).filter(m => m.kind === "moved").map(m => m.data), [
    {from:"alpha", to:"beta"}, {from:"beta", to:"alpha"},
  ]);
  assert.deepEqual((await request("alpha", layout, tab)).result, {tabId:tab});
  pending.finish();
  lookup.finish();
  for (const reply of await Promise.all([oldRead, oldList])) assert.equal(reply.error?.code, "tab_not_owned");
  console.log("PASS: ordered tab handovers, retired read and list, unaffected sibling and fresh read");

  for (const action of ["ungroup", "release", "close"]) {
    const pending = holdNext(chrome.debugger, "sendCommand");
    const read = request("alpha", layout, tab);
    await pending.entered;
    if (action === "ungroup") {
      const start = port.sent.length;
      await chrome.tabs.onUpdated.fire(tab, {groupId:-1, url:"about:blank"});
      assert.deepEqual(port.sent.slice(start).filter(m => m.type === "event").map(m => m.kind), ["released"]);
      assert.equal((await request("alpha", layout, tab)).error.code, "tab_not_owned");
      await move(11);
    } else if (action === "release") {
      assert.equal((await request("alpha", "navak.releaseSession")).ok, true);
      assert.equal((await request("alpha", layout, sibling)).error.code, "tab_not_owned");
      assert.equal((await request("alpha", "navak.openTab")).ok, true);
      await move(13);
    } else {
      assert.equal((await request("alpha", "navak.closeTab", tab)).ok, true);
    }
    pending.finish();
    assert.equal((await read).error?.code, "tab_not_owned", action);
    if (action !== "close") assert.equal((await request("alpha", layout, tab)).ok, true);
  }
  console.log("PASS: pending tab reads revoked on ungroup, release and close");

  const rename = holdNext(chrome.tabGroups, "update");
  const opening = request("gamma", "navak.openTab");
  await rename.entered;
  const newTab = nextTab - 1;
  await move(12, newTab);
  rename.finish();
  assert.equal((await opening).error?.code, "tab_not_owned", "handover during initial grouping");
  assert.equal((await request("gamma", layout, newTab)).error?.code, "tab_not_owned");
  assert.equal((await request("beta", layout, newTab)).ok, true);

  const captured = Promise.withResolvers(), finish = Promise.withResolvers();
  const get = chrome.tabs.get;
  chrome.tabs.get = async id => {
    const snapshot = await get(id);
    captured.resolve(id);
    await finish.promise;
    return snapshot;
  };
  const checking = request("beta", "navak.openTab");
  const checkedTab = await captured.promise;
  await move(-1, checkedTab);
  finish.resolve();
  assert.equal((await checking).error?.code, "tab_not_owned", "move while membership read was pending");
  chrome.tabs.get = get;
  const startedGroup = Promise.withResolvers(), failedGroup = Promise.withResolvers();
  const group = chrome.tabs.group;
  chrome.tabs.group = async ({tabIds:[id]}) => {
    chrome.tabs.group = group;
    startedGroup.resolve(id);
    await failedGroup.promise;
    throw Error("group unavailable");
  };
  const retrying = request("beta", "navak.openTab");
  const movedTab = await startedGroup.promise;
  await move(13,movedTab);
  failedGroup.resolve();
  assert.equal((await retrying).error?.code, "tab_not_owned", "retry must preserve the chosen group");
  assert.equal(membership.get(movedTab),13);
  assert.equal((await request("alpha", layout, movedTab)).ok,true);
  for (const currentGroup of [13, -1]) {
    const newId = nextTab;
    chrome.tabs.group = async () => {
      chrome.tabs.group = group;
      membership.set(newId,currentGroup);
      throw Error("group unavailable");
    };
    const result = await request("beta", "navak.openTab");
    if (currentGroup === -1) assert.equal(result.ok,true,"ungrouped tab may retry in its own window");
    else {
      assert.equal(result.error?.code,"tab_not_owned","moved tab before its event arrived");
      assert.equal(membership.get(newId),currentGroup);
    }
  }
  console.log("PASS: owner movement during initial grouping and a delayed membership read");
}

async function checkNegotiatedDeliveries(port) {
  await send(port, {type:"transport", capability:COMMAND_PARTS});
  await send(port, {type:"transport", capability:COMMAND_DELIVERY});
  await send(port, {type:"welcome", proto:1, paired:true, owner_link:"test-link"});

  function command(total, transfer) {
    const wire = transfer.toString(16).padStart(22, "A");
    const body = {type:"cmd", id:1, session:"fixture", method:"navak.listTabs", params:""};
    body.params = "x".repeat(total - Buffer.byteLength(JSON.stringify(body)));
    const parts = fragment(body, transfer).map(part => ({...part, id:wire}));
    return {meta:{type:"cmd_delivery", id:wire, transfer, total}, parts, body};
  }

  for (const [index,total] of [128, 1024*1024, 8*1024*1024].entries()) {
    const {meta,parts} = command(total, index+1);
    const before = results(port).length;
    await send(port, meta);
    await deliver(port, parts);
    assert.deepEqual(results(port).slice(before), [{type:"res", id:meta.id, ok:true, result:{tabs:[]}}]);
  }
  // A bare body, or a replay from a completed transfer, cannot dispatch an operation.
  const prior = command(128, 3);
  const beforeReplay = results(port).length;
  await send(port, prior.body);
  await send(port, prior.meta);
  await deliver(port, prior.parts);
  assert.equal(results(port).length, beforeReplay);

  const interrupted = command(128, 4);
  await send(port, interrupted.meta);
  await chrome.commands.onCommand.fire("stop-agent");
  assert.equal(results(port).at(-1).id, interrupted.meta.id);
  assert.equal(results(port).at(-1).error.code, "stopped_by_user");
  await send(port, {type:"stop_guard", owner_link:"current-link", stop_id:port.sent.findLast(m => m.type === "stop").stop_id});
  assert.equal((await ownerResume()).stopped, false);
  const current = command(128, 5);
  await send(port, current.meta);
  await deliver(port, interrupted.parts);
  await deliver(port, current.parts);
  assert.equal(results(port).at(-1).id, current.meta.id);
  assert.equal(results(port).at(-1).ok, true);

  const partial = command(1024*1024, 6);
  await send(port, partial.meta);
  await send(port, partial.parts[0]);
  await send(port, {type:"status",engine:"reconnecting"});
  await send(port, {type:"welcome",proto:1,paired:true,owner_link:"next-link"});
  const afterReset = results(port).length;
  await deliver(port, partial.parts.slice(1));
  assert.equal(results(port).length, afterReset);

  const mismatch = command(128,7);
  await send(port,mismatch.meta);
  await send(port,{...mismatch.parts[0],id:current.meta.id});
  assert.equal(results(port).at(-1).id,mismatch.meta.id);
  assert.equal(results(port).at(-1).error.code,"bad_request");

  const pending = command(128,8);
  await send(port,pending.meta);
  await port.onDisconnect.fire();
  const afterEof = results(port).length;
  await deliver(port,pending.parts);
  assert.equal(results(port).length,afterEof);
}

try {
  await send(port,{type:"welcome",proto:1,paired:true});
  await send(port,parts[0]);
  assert.equal(results(port).at(-1).ok,false,"a legacy host cannot supply parts");
  await send(port,{type:"transport",capability:COMMAND_PARTS});
  await send(port,{type:"welcome",proto:1,paired:false});
  await send(port,{...parts[0],transfer:2});
  assert.equal(results(port).at(-1).ok,false);
  await send(port,{type:"paired"});
  const pending=fragment(cmd,3);
  const beforeStop=results(port).length;
  await send(port,pending[0]);
  await chrome.commands.onCommand.fire("stop-agent");
  assert.deepEqual(results(port).slice(beforeStop),[
    {type:"res",id:cmd.id,ok:false,error:{code:"stopped_by_user",message:"stopped_by_user"}},
  ],"Stop must settle the unfinished command immediately");
  await deliver(port,pending.slice(1));
  await send(port,{type:"resume"});
  assert.equal((await popup("status")).stopped,true,"native resume cleared owner Stop");
  await ownerResume();
  await deliver(port,pending);
  assert.equal(results(port).length,beforeStop+1,"stopped parts must not send another response after resume");
  const valid=fragment(cmd,4);
  await deliver(port,valid);
  assert.deepEqual(results(port).filter(r=>r.ok),[{type:"res",id:cmd.id,ok:true,result:{tabs:[]}}]);
  await deliver(port,valid);
  assert.equal(results(port).filter(r=>r.ok).length,1,"replay dispatched twice");
  const owned=fragment({...cmd,method:"navak.closeTab",tab:900},5);
  await deliver(port,owned);
  assert.equal(results(port).at(-1).error.code,"tab_not_owned","existing ownership check was skipped");
  const reconnect=fragment(cmd,6);
  await send(port,reconnect[0]);
  await send(port,{type:"status",engine:"reconnecting"});
  await send(port,{type:"status",engine:"connected"});
  await send(port,{type:"welcome",proto:1,paired:true});
  await deliver(port,reconnect.slice(1));
  assert.equal(results(port).filter(r=>r.ok).length,1);
  await port.onDisconnect.fire();
  await chrome.alarms.onAlarm.fire({name:RECONNECT_ALARM});
  const fresh=ports.at(-1);
  assert.notEqual(port,fresh);
  await send(fresh,{type:"transport",capability:COMMAND_PARTS});
  await send(fresh,{type:"welcome",proto:1,paired:true});
  await deliver(port,fragment(cmd,7));
  assert.equal(results(fresh).length,0,"a callback from a disconnected port was accepted");
  await deliver(fresh,parts);
  assert.equal(results(fresh).filter(r=>r.ok).length,1);
  const timed=fragment({...cmd,id:"expired"},2);
  const beforeTimeout=results(fresh).length;
  const realTimer=globalThis.setTimeout;
  let expire;
  try {
    globalThis.setTimeout=fn=>{expire=fn;return null;};
    await send(fresh,timed[0]);
    expire();
  } finally { globalThis.setTimeout=realTimer; }
  await deliver(fresh,timed.slice(1));
  await deliver(fresh,timed);
  assert.deepEqual(results(fresh).slice(beforeTimeout),[
    {type:"res",id:"expired",ok:false,error:{code:"bad_request",message:"incomplete command transfer"}},
  ]);
  await send(fresh,{type:"cmd",id:73,method:"navak.openTab",session:"fixture",params:{title:"Пример"}});
  assert.equal(groupTitles.at(-1),"Navak · Пример");
  assert.equal(badgeTexts.at(-1),"●1");
  // Stop also settles work already dispatched, even if the browser is still
  // looking up a tab. Resuming must not publish the old result.
  let entered, finishLookup;
  const enteredLookup = new Promise(resolve => { entered = resolve; });
  chrome.tabs.get = () => {
    entered();
    return new Promise(resolve => { finishLookup = resolve; });
  };
  const pendingList = send(fresh, {type:"cmd", id:"pending-list", method:"navak.listTabs", session:"fixture"});
  await enteredLookup;
  await chrome.commands.onCommand.fire("stop-agent");
  assert.deepEqual(results(fresh).filter(r => r.id === "pending-list").map(r => r.error?.code), ["stopped_by_user"]);
  assert.equal(badgeTexts.at(-1),"■");
  const whileStopped=fragment({...cmd,id:"already-stopped"},3);
  const beforeRejected=results(fresh).length;
  await deliver(fresh,whileStopped);
  await ownerResume();
  finishLookup({id:41, title:"Fixture tab", url:"about:blank"});
  await pendingList;
  assert.equal(results(fresh).filter(r => r.id === "pending-list").length, 1);
  await deliver(fresh,whileStopped);
  assert.deepEqual(results(fresh).slice(beforeRejected),[
    {type:"res",id:"already-stopped",ok:false,error:{code:"stopped_by_user",message:"stopped_by_user"}},
  ]);

  // A delayed attachment belongs to the command that requested it. A later
  // resume must release that attachment without dispatching the pending read.
  chrome.tabs.get = async () => ({id:41, groupId:11, url:"about:blank"});
  let attaching, finishAttach, detached = 0, reads = 0;
  const enteredAttach = new Promise(resolve => { attaching = resolve; });
  chrome.debugger.attach = () => {
    attaching();
    return new Promise(resolve => { finishAttach = resolve; });
  };
  chrome.debugger.detach = async ({tabId}) => { assert.equal(tabId,41); detached++; };
  chrome.debugger.sendCommand = async () => { reads++; return {}; };
  const pendingRead = send(fresh, {type:"cmd",id:"pending-layout",session:"fixture",tab:41,method:"Page.getLayoutMetrics"});
  await enteredAttach;
  await chrome.commands.onCommand.fire("stop-agent");
  await ownerResume();
  finishAttach();
  await pendingRead;
  assert.equal(detached, 1);
  assert.equal(reads, 0);
  assert.deepEqual(results(fresh).filter(r=>r.id==="pending-layout").map(r=>r.error?.code), ["stopped_by_user"]);

  // Popup transitions follow the owner's order even when the first save is slow.
  await chrome.commands.onCommand.fire("stop-agent");
  const stored = [];
  let startedSave, finishSave;
  const saveStarted = new Promise(resolve => { startedSave = resolve; });
  const waitSave = new Promise(resolve => { finishSave = resolve; });
  chrome.storage.session.set = async ({navak}) => {
    stored.push(navak.stopped);
    if (stored.length === 1) { startedSave(); await waitSave; }
  };
  const seen = fresh.sent.length;
  const oldPopup = await popup("status");
  const resumePopup = popup("resume", {stopId:oldPopup.stopId});
  await saveStarted;
  await send(fresh,{type:"cmd",id:"saving",session:"fixture",method:"navak.listTabs"});
  assert.equal(results(fresh).at(-1).error.code,"stopped_by_user");
  const stopPopup = popup("stop");
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(fresh.sent.slice(seen).map(m => m.type), ["res","stop"]);
  finishSave();
  await Promise.all([resumePopup, stopPopup]);
  assert.deepEqual(stored, [false,true]);
  assert.equal((await popup("resume", {stopId:oldPopup.stopId})).stopped,true);
  assert(!fresh.sent.slice(seen).some(m => m.type === "resume"));

  await ownerResume();
  chrome.debugger.attach = async () => {};
  const readLayout = id => send(fresh,{type:"cmd",id,session:"fixture",tab:41,method:"Page.getLayoutMetrics"});
  const attachedBeforeIdle = detached;
  mock.timers.enable({apis:["Date","setTimeout","setInterval"], now:0});
  try {
    await readLayout("idle-first-action");
    mock.timers.tick(15_000);
    await readLayout("idle-last-action");
    mock.timers.tick(29_999);
    await chrome.debugger.onEvent.fire({tabId:41}, "Page.lifecycleEvent", {});
    assert.equal(detached, attachedBeforeIdle, "last action gets its full idle interval");
    mock.timers.tick(1);
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(detached, attachedBeforeIdle+1, "passive events must not extend the idle attachment");
    const beforeLateEvent = fresh.sent.length;
    await chrome.debugger.onEvent.fire({tabId:41}, "Page.lifecycleEvent", {});
    assert.equal(fresh.sent.length, beforeLateEvent);
  } finally {
    mock.timers.reset();
  }
  console.log("PASS: idle attachment expires 30 seconds after the last action");
  await readLayout("read-layout");
  assert.equal(results(fresh).at(-1).ok,true);

  // Observe what reaches the native port, before the engine formats the log.
  const privateValue = "private-network-fixture";
  const requestId = "23.7";
  const resource = "https://assets.example.test/data";
  const address = `https://user:${privateValue}@assets.example.test/data?token=${privateValue}#${privateValue}`;
  const emitNetwork = (method, params) => chrome.debugger.onEvent.fire({tabId:41}, method, {requestId, ...params});
  const firstNetwork = fresh.sent.length;
  await emitNetwork("Network.requestWillBeSent", {
    type:"Fetch", documentURL:address, initiator:{description:privateValue},
    request:{method:"POST",url:address,postData:privateValue,postDataEntries:[{bytes:privateValue}],
      headers:{aUtHoRiZaTiOn:privateValue,Cookie:privateValue,Accept:"application/json, */*;q=0.5",
        "Content-Type":`multipart/form-data; boundary=${privateValue}`, "X-Private-Label":privateValue}},
    redirectResponse:{url:address,headers:{"Set-Cookie":privateValue}},
  });
  await emitNetwork("Network.responseReceived", {
    response:{status:200,url:address,mimeType:"application/json",statusText:privateValue,
      headers:{"sEt-CoOkIe":privateValue,"content-length":"12","x-custom":privateValue}},
  });
  await emitNetwork("Network.loadingFinished", {other:privateValue});
  await emitNetwork("Network.loadingFailed", {errorText:privateValue});
  await emitNetwork("Network.loadingFailed", {errorText:"net::ERR_TIMED_OUT"});
  await emitNetwork("Network.responseReceivedExtraInfo", {headersText:privateValue});
  await emitNetwork("Network.webSocketFrameReceived", {response:{payloadData:privateValue}});
  await emitNetwork("Network.responseReceived", {response:{url:"https://shop.test/" + "a".repeat(2050),status:999,mimeType:"custom/type"}});
  await emitNetwork("Network.requestWillBeSent", {type:"unknown",request:{method:"private",url:"data:text/plain,private",headers:[]}});
  const observed = fresh.sent.slice(firstNetwork);
  assert(!JSON.stringify(observed).includes(privateValue), "private network fields reached the native port");
  assert.deepEqual(observed[0].data.params.redirectResponse, {}, "a redirect must reach the log as an empty marker");
  assert(!("redirectResponse" in observed.at(-1).data.params));
  assert.deepEqual(observed.map(m => m.data.params), [
    {requestId,type:"Fetch",redirectResponse:{},request:{method:"POST",url:resource,headers:{
      Authorization:"‹hidden›",Cookie:"‹hidden›",Accept:"application/json, */*","Content-Type":"multipart/form-data"}}},
    {requestId,response:{url:resource,mimeType:"application/json",status:200,headers:{"Set-Cookie":"‹hidden›","Content-Length":"12"}}},
    {requestId}, {requestId,errorText:"failed"}, {requestId,errorText:"net::ERR_TIMED_OUT"},
    {requestId,response:{url:"",mimeType:"",headers:{}}},
    {requestId,type:"Other",request:{method:"OTHER",url:"",headers:{}}},
  ]);

  console.log("PASS: bounded network diagnostics and private fields excluded before native messaging");
  const beforeReset = detached;
  await send(fresh,{type:"status",engine:"reconnecting"});
  assert.equal(detached,beforeReset+1);
  await send(fresh,{type:"welcome",proto:1,paired:true});
  const beforeEvent = fresh.sent.length;
  await chrome.debugger.onEvent.fire({tabId:41}, "Page.lifecycleEvent", {});
  assert.equal(fresh.sent.length,beforeEvent,"reset retained the old attachment");

  let beganRemoval, finishRemoval;
  const removing = new Promise(resolve => { beganRemoval = resolve; });
  const removalSave = new Promise(resolve => { finishRemoval = resolve; });
  chrome.storage.session.set = async () => { beganRemoval(); await removalSave; };
  const removed = chrome.tabs.onRemoved.fire(41);
  await removing;
  await send(fresh,{type:"status",engine:"reconnecting"});
  const reconnected = send(fresh,{type:"welcome",proto:1,paired:true});
  finishRemoval();
  await Promise.all([removed,reconnected]);
  assert(!fresh.sent.slice(beforeEvent).some(m => m.type === "event" && m.kind === "closed"));

  await send(fresh,{type:"cmd",id:"fresh-tab",method:"navak.openTab",session:"fixture",params:{}});
  await chrome.commands.onCommand.fire("stop-agent");
  let beganStoppedSave, finishStoppedSave;
  const stoppedSave = new Promise(resolve => { beganStoppedSave = resolve; });
  const waitStoppedSave = new Promise(resolve => { finishStoppedSave = resolve; });
  chrome.storage.session.set = async () => { beganStoppedSave(); await waitStoppedSave; };
  const beforeStoppedEvent = fresh.sent.length;
  const stoppedRemoval = chrome.tabs.onRemoved.fire(41);
  await stoppedSave;
  const resumedAgain = ownerResume();
  await new Promise(resolve => setImmediate(resolve));
  finishStoppedSave();
  await Promise.all([stoppedRemoval,resumedAgain]);
  assert(!fresh.sent.slice(beforeStoppedEvent).some(m => m.type === "event" && m.kind === "closed"));
  await send(fresh, {type:"status",engine:"stop_only"});
  let writeStarted, releaseWrite;
  const writing = new Promise(resolve => { writeStarted = resolve; });
  chrome.storage.session.set = () => new Promise(resolve => { releaseWrite = resolve; writeStarted(); });
  const settling = send(fresh,{type:"protective_stop",receipt:"fixture-receipt"});
  await writing;
  assert.equal((await popup("status")).stopped,true);
  assert(!fresh.sent.some(m => m.type === "stop_applied"));
  releaseWrite();
  await settling;
  assert.deepEqual(fresh.sent.at(-1),{type:"stop_applied",receipt:"fixture-receipt"});
  assert.equal((await popup("resume",{stopId:"retired"})).stopped,true);
  console.log("PASS: stop-only link acknowledges after storage and rejects stale resume");
} finally {
  await ports.at(-1).onDisconnect.fire();
}
console.log("PASS: 5 MiB Unicode, bounds, replay, pairing, single Stop/timeout replies, reconnect, port replacement, ownership checks, badge and group labels");

// A separate module graph models MV3 unloading all module globals; only session
// storage survives. Hold its initial read while events wake the replacement.
const scratch = mkdtempSync(join(tmpdir(), "navak-worker-"));
try {
  let saved = {navak:{owners:{}, groups:{}, paired:true}};
  const memory = {
    get:async () => structuredClone(saved),
    set:async value => { saved = structuredClone(value); },
  };
  async function boot(name, configure = () => {}) {
    globalThis.chrome = fixture(memory);
    configure(chrome);
    const dir = join(scratch, name);
    cpSync(new URL("../extension/chromium/", import.meta.url), dir, {recursive:true});
    await import(pathToFileURL(join(dir,"background.js")));
  }
  for (const ending of ["failed","stopped","replaced"]) {
    const previous=saved,write=memory.set;
    saved={navak:{owners:{},groups:{},stopped:true}};
    let opened=0;
    await boot("final-native-pair-"+ending,api=>{api.tabs.create=async ()=>{opened++;return {id:41};};});
    await chrome.runtime.onStartup.fire();
    const source=ports.at(-1), ticket={id:crypto.randomUUID(),code:"02004567"};
    let disconnected=false;
    source.disconnect=()=>{disconnected=true;void source.onDisconnect.fire();};
    const open=()=>send(source,{type:"native_tab_command",command:{grant:ticket.id,group:crypto.randomUUID(),
      delivery:crypto.randomUUID(),action:{kind:"open_blank",label:"fixture"}}});
    try {
      await send(source,{type:"welcome",proto:1,native_pairing:true,native_tabs:true,native_resume:true});
      await send(source,{type:"protective_stop",receipt:"current"});
      await send(source,{type:"native_resume_offer",ticket});
      const shown=await popup("status");
      await popup("resume",{stopId:shown.stopId,resumeDecision:shown.resumeDecision});
      await send(source,{type:"native_resume_apply",ticket});
      assert.equal(source.sent.at(-1).type,"native_resume_applied");
      const writing=Promise.withResolvers(),release=Promise.withResolvers(),restore=Promise.withResolvers();
      let failedWrite=false;
      memory.set=async value=>{
        if(value.navak.paired && !value.navak.nativeResumePending){
          writing.resolve();await release.promise;
          if(ending==="failed"){failedWrite=true;throw new Error("final pairing storage failure");}
        }
        if(failedWrite && value.navak.stopped)await restore.promise;
        return write(value);
      };
      const result=send(source,{type:"paired",grant:ticket.id}).then(()=>null,error=>error);
      await writing.promise;
      const during=open();
      await new Promise(resolve=>setImmediate(resolve));
      assert.equal(opened,0,"no native OpenBlank while final pair persistence is pending");
      assert.equal((await popup("status")).paired,false);
      let stopped;
      if(ending==="stopped"){
        stopped=popup("stop");
        await new Promise(resolve=>setImmediate(resolve));
      }else if(ending==="replaced"){
        await source.onDisconnect.fire();
        await chrome.alarms.onAlarm.fire({name:RECONNECT_ALARM});
      }
      release.resolve();
      const error=await result;
      await during;
      if(ending==="failed")assert.match(String(error),/final pairing storage failure/);
      if(stopped)await stopped;
      await new Promise(resolve=>setImmediate(resolve));
      const status=await popup("status");
      assert.equal(status.stopped,true);assert.equal(status.paired,false);
      await open();assert.equal(opened,0);
      if(ending==="failed"){
        assert.ok(disconnected || source.sent.some(m=>m.type==="stop"),"retire the grant at the engine after the failed write");
        assert.equal(source.sent.some(m=>m.native_stop_sequence),false,"no invented owner gesture");
        await chrome.alarms.onAlarm.fire({name:RECONNECT_ALARM});
        assert.equal(ports.at(-1),source,"no replacement hello before the restored Stop is saved");
        restore.resolve();
        await new Promise(resolve=>setImmediate(resolve));
      }
      if(ending==="stopped"){
        assert.equal(saved.navak.stopReason,"popup","preserve the owner's newer Stop");
        assert.equal(source.sent.filter(m=>m.type==="stop").length,1);
      }
      if(ending!=="stopped"){
        await chrome.alarms.onAlarm.fire({name:RECONNECT_ALARM});
        await new Promise(resolve=>setImmediate(resolve));
        const replacement=ports.at(-1);assert.notEqual(replacement,source);
        assert.equal(replacement.sent[0].stopped,true,"replacement hello must carry the restored Stop");
        await replacement.onDisconnect.fire();
      }
      assert.equal(saved.navak.stopped,true);assert.equal(saved.navak.paired,false);
    } finally {memory.set=write;await source.onDisconnect.fire();saved=previous;}
  }
  console.log("PASS: final native pair persistence gates commands across storage failure, Stop and port replacement");
  {
    const previous=saved, write=memory.set;
    saved={navak:{owners:{},groups:{},stopped:false}};
    let opened=0;
    await boot("native-resume",api=>{api.tabs.create=async ()=>{opened++;return {id:41};};});
    await chrome.runtime.onStartup.fire();
    const native=ports.at(-1);
    const welcome={type:"welcome",proto:1,paired:false,native_pairing:true,native_tabs:true,native_resume:true};
    const a={id:"11223344-1234-4231-ab12-123456789010",code:"00234567"};
    const b={...a,id:"11223344-1234-4231-ab12-123456789011"};
    const offer=ticket=>send(native,{type:"native_resume_offer",ticket});
    const apply=ticket=>send(native,{type:"native_resume_apply",ticket});
    const count=type=>native.sent.filter(m=>m.type===type).length;
    async function button(){
      const shown=await popup("status");
      assert.equal(shown.resumeCode,a.code,"fresh stopped native offer must be visible");
      assert.ok(shown.resumeDecision && shown.stopId);
      return {stopId:shown.stopId,resumeDecision:shown.resumeDecision};
    }
    try {
      await send(native,welcome);
      await popup("stop");
      await send(native,{type:"protective_stop",receipt:"challenge-A"});
      await offer(a);
      const first=await button();
      // Some Chromium versions omit documentId on messages from actual action popups.
      // Only the browser-registered instance may use the decision it was shown.
      const lookup=chrome.runtime.getContexts;
      const instance=chrome.runtime.getURL("popup.html")+"?instance=733c21ee-943a-4b88-b120-3bb9639e4181";
      const withoutId={url:instance,documentId:undefined};
      const popupContext={contextType:"POPUP",documentUrl:instance,documentId:"first-instance"};
      let contexts=[popupContext];
      chrome.runtime.getContexts=async ({contextTypes,documentUrls})=>{
        assert.deepEqual(contextTypes,["POPUP"]);
        assert.deepEqual(documentUrls,[instance]);
        return contexts;
      };
      try {
        const current=await popup("status",{},withoutId);
        assert.equal(current.resumeCode,a.code);
        assert.notEqual(current.resumeDecision,first.resumeDecision);
        assert.equal((await popup("status",{},{...withoutId,tab:{id:37}})).resumeDecision,null);
        for(const invalid of [[],[popupContext,popupContext],
          [{...popupContext,contextType:"TAB"}],[{...popupContext,documentUrl:instance+"0"}]]) {
          contexts=invalid;
          assert.equal((await popup("status",{},withoutId)).resumeDecision,null);
        }
        contexts=[{...popupContext,documentId:"replacement-instance"}];
        await popup("resume",{stopId:current.stopId,resumeDecision:current.resumeDecision},withoutId);
        assert.equal(count("native_resume_confirm"),0);
        chrome.runtime.getContexts=async()=>{throw Error("context is unavailable")};
        assert.equal((await popup("status",{},withoutId)).resumeDecision,null);
      } finally {chrome.runtime.getContexts=lookup;}
      await send(native,{type:"protective_stop",receipt:"challenge-A"});
      assert.deepEqual(await button(),first,"repeated protective poll must preserve the current decision");
      await popup("resume",first,{documentId:"other-popup"});
      await popup("resume",first,{tab:{id:37}});
      await popup("resume",first,{frameId:2});
      await apply(a);
      assert.equal(count("native_resume_confirm"),0);
      assert.equal(count("native_resume_applied"),0);
      await offer(b);
      await popup("resume",first);
      const second=await button();
      await popup("resume",second);
      await popup("resume",second);
      assert.equal(count("native_resume_confirm"),1);
      assert.deepEqual(native.sent.at(-1),{type:"native_resume_confirm",ticket:b});
      assert.equal((await popup("status")).stopped,true);
      assert.equal(saved.navak.stopped,true);
      await apply(a);
      await send(native,{type:"paired",grant:b.id});
      assert.equal((await popup("status")).paired,false);
      await send(native,{type:"native_resume_clear"});
      await apply(b);
      assert.equal(count("native_resume_applied"),0);
      await offer(a);
      await popup("resume",await button());
      const entered=Promise.withResolvers(), finish=Promise.withResolvers();
      memory.set=async value=>{
        if(!value.navak.stopped){entered.resolve();await finish.promise;}
        return write(value);
      };
      const pending=apply(a);
      await entered.promise;
      const stopping=popup("stop");
      await new Promise(resolve=>setImmediate(resolve));
      finish.resolve();
      await Promise.all([pending,stopping]);memory.set=write;
      assert.equal(count("native_resume_applied"),0);
      assert.equal(saved.navak.stopped,true);
      const stops=native.sent.filter(m=>m.type==="stop");
      assert.deepEqual(stops.map(m=>m.native_stop_sequence),[1,2]);
      assert.notEqual(stops[0].stop_id,stops[1].stop_id);
      await send(native,{type:"protective_stop",receipt:"challenge-B"});
      await offer(b);
      await popup("resume",await button());
      memory.set=async value=>{
        if(!value.navak.stopped) throw new Error("synthetic resume storage failure");
        return write(value);
      };
      await assert.rejects(apply(b),/synthetic resume storage failure/);
      assert.equal(count("native_resume_applied"),0);
      assert.equal((await popup("status")).stopped,true);
      memory.set=write;
      await apply(b);
      assert.deepEqual(native.sent.at(-1),{type:"native_resume_applied",ticket:b});
      assert.equal(saved.navak.stopped,false);
      assert.equal((await popup("status")).paired,false);
      const interruptedState=structuredClone(saved);
      const open=ticket=>send(native,{type:"native_tab_command",command:{grant:ticket.id,group:crypto.randomUUID(),
        delivery:crypto.randomUUID(),action:{kind:"open_blank",label:"owner"}}});
      await open(b);
      assert.equal(opened,0);
      await send(native,{type:"native_resume_clear"});
      assert.equal((await popup("status")).stopped,true);
      await offer(b);
      const afterClear=await button();
      assert.notEqual(afterClear.resumeDecision,second.resumeDecision);
      await popup("resume",afterClear);
      await apply(b);
      await send(native,{type:"paired",grant:a.id});
      assert.equal((await popup("status")).paired,false);
      await send(native,{type:"paired",grant:b.id});
      assert.equal((await popup("status")).paired,true);
      await open(a);
      assert.equal(opened,0,"old tab grants cannot return after a fresh pairing");
      await send(native,{type:"protective_stop",receipt:"challenge-B"});
      assert.equal((await popup("status")).stopped,false);
      await chrome.commands.onCommand.fire("stop-agent");
      assert.equal(native.sent.filter(m=>m.type==="stop").at(-1).native_stop_sequence,3);
      await send(native,{type:"protective_stop",receipt:"challenge-C"});
      await offer(a);
      await popup("resume",await button());
      await native.onDisconnect.fire();
      await chrome.alarms.onAlarm.fire({name:RECONNECT_ALARM});
      const replacement=ports.at(-1);assert.notEqual(replacement,native);
      await send(replacement,welcome);
      await send(replacement,{type:"native_resume_apply",ticket:a});
      await send(native,{type:"native_resume_apply",ticket:a});
      assert.equal((await popup("status")).stopped,true);
      assert.equal(replacement.sent.some(m=>m.type==="native_resume_applied"),false);
      await popup("stop");
      assert.equal(replacement.sent.filter(m=>m.type==="stop").at(-1).native_stop_sequence,1);
      await send(replacement,{type:"protective_stop",receipt:"new-port-stop"});
      await send(replacement,{type:"native_resume_offer",ticket:a});
      const pendingClick=await button();
      const lookupStarted=Promise.withResolvers(), finishLookup=Promise.withResolvers();
      const inspect=chrome.runtime.getContexts;
      chrome.runtime.getContexts=async filter=>{
        lookupStarted.resolve();
        await finishLookup.promise;
        return inspect(filter);
      };
      try {
        const decision=popup("resume",pendingClick);
        await lookupStarted.promise;
        await replacement.onDisconnect.fire();
        await chrome.alarms.onAlarm.fire({name:RECONNECT_ALARM});
        const next=ports.at(-1);
        assert.notEqual(next,replacement);
        await send(next,{type:"welcome",proto:1,paired:true,owner_link:"other-link"});
        finishLookup.resolve();
        await decision;
        assert(saved.navak.stopped,"a decision belongs to the connection on which lookup started");
        assert(!next.sent.some(m=>m.type==="resume"||m.type==="native_resume_confirm"));
        await next.onDisconnect.fire();
      } finally {
        finishLookup.resolve();
        chrome.runtime.getContexts=inspect;
      }
      saved=interruptedState;
      await boot("restart-before-native-paired");
      await chrome.runtime.onStartup.fire();
      const rebooted=ports.at(-1);
      assert.equal(rebooted.sent[0].stopped,true,"a restarted worker cannot finish an interrupted pairing");
      await send(rebooted,welcome);
      await send(rebooted,{type:"paired",grant:b.id});
      assert.equal((await popup("status")).paired,false);
      await rebooted.onDisconnect.fire();
      console.log("PASS: native Resume binds the popup gesture, Stop, connection and fresh pairing");
    } finally { await native.onDisconnect.fire();memory.set=write;saved=previous; }
  }
  {
    const previous = saved;
    saved = {navak:{owners:{"41":"fixture"}, groups:{fixture:{groupId:11, title:"fixture"}}, paired:true, stopped:false}};
    let reads = 0;
    await boot("pairing-with-saved-tab", api => {
      api.tabGroups.get = async id => ({id, color:"blue", title:"fixture"});
      api.debugger.detach = async () => {};
      api.tabs.get = async id => { reads++; return {id, groupId:11, url:"about:blank", title:"fixture"}; };
    });
    await chrome.runtime.onStartup.fire();
    const native = ports.at(-1);
    try {
      await send(native, {type:"welcome", proto:1, paired:false, native_pairing:true});
      const offer = "11aa2233-1234-4231-ab12-123456789010", code = "44216972";
      await send(native, {type:"pair", offer, code});
      const shown = await popup("status");
      await popup("pairAllow", {code, pairId:shown.pairId});
      assert.deepEqual(native.sent.at(-1), {type:"pair_confirm", offer, code});
      await send(native, {type:"paired"});
      assert.equal((await popup("status")).owned, 1);
      reads = 0;
      const start = native.sent.length;
      await chrome.tabs.onUpdated.fire(41, {url:"about:blank#synthetic-navigation"});
      const command = {type:"cmd", id:1, session:"fixture", method:"navak.listTabs"};
      await send(native, command);
      await send(native, {type:"transport", capability:COMMAND_PARTS});
      await deliver(native, fragment({...command, id:"fragmented", params:"x".repeat(1024 * 1024)}, 1));
      await send(native, {type:"transport", capability:COMMAND_DELIVERY});
      const id = "A".repeat(22);
      const frames = fragment(command, 2).map(frame => ({...frame, id}));
      await send(native, {type:"cmd_delivery", id, transfer:2, total:frames[0].total});
      await deliver(native, frames);
      await send(native, {type:"status", engine:"reconnecting"});
      await send(native, {type:"welcome", proto:1, paired:true});
      await chrome.tabs.onUpdated.fire(41, {url:"about:blank#second-greeting"});
      const data = native.sent.slice(start).filter(frame => ["event", "res"].includes(frame.type));
      assert.deepEqual({reads, types:data.map(frame => frame.type)}, {reads:0, types:[]});
      await send(native, {type:"protective_stop", receipt:"quiet-stop"});
      assert.deepEqual(native.sent.at(-1), {type:"stop_applied", receipt:"quiet-stop"});
      const halted = await popup("status");
      assert.equal(halted.stopped, true);
      assert.equal(halted.stopId, null, "a native port without resume support exposed a resume action");
      const beforeResume = native.sent.length;
      assert.equal((await popup("resume", {stopId:"quiet-stop"})).stopped, true);
      assert(!native.sent.slice(beforeResume).some(frame => frame.type === "resume"));
    } finally { await native.onDisconnect.fire(); saved = previous; }
  }

  {
    const previous = saved;
    saved = {navak:{owners:{}, groups:{}, stopped:false}};
    const tabs = new Map(), groups = new Map(), created = [];
    let blockCreate;
    await boot("owned-native-tabs", api => {
      api.tabs.create = async options => {
        created.push(options);
        const tab = {id:100 + created.length, groupId:-1};
        tabs.set(tab.id, tab);
        if (blockCreate) await blockCreate.promise;
        return {...tab};
      };
      api.tabs.group = async ({tabIds:[id],groupId = groups.size + 20}) => {
        tabs.get(id).groupId = groupId;
        groups.set(groupId, groups.get(groupId) ?? {});
        return groupId;
      };
      api.tabs.get = async id => ({...tabs.get(id),url:"https://example.test/private",title:"private title"});
      api.tabGroups.update = async (id, change) => groups.set(id, change);
    });
    await chrome.runtime.onStartup.fire();
    const native = ports.at(-1), grant = crypto.randomUUID(), a = crypto.randomUUID(), b = crypto.randomUUID();
    const reports = () => native.sent.filter(frame => frame.type === "native_tab_report").map(frame => frame.report.event);
    const make = (group, action) => ({grant,group,delivery:crypto.randomUUID(),action});
    const command = value => send(native, {type:"native_tab_command",command:value});
    const open = make(a,{kind:"open_blank",label:"A"});
    try {
      await send(native,{type:"welcome",proto:1,paired:false,native_pairing:true,native_tabs:true});
      await send(native,{type:"paired",grant});
      await command(open);
      assert.equal(created.length,0);
      await send(native,{type:"pair",code:"00234567",offer:grant});
      assert.equal(badgeTexts.at(-1), "?");
      assert.deepEqual({...badgeColors}, {text:"#202124",background:"#f29900"}, "pairing badge colors");
      await popup("pairAllow",{code:"00234567",pairId:(await popup("status")).pairId});
      await send(native,{type:"paired",grant:crypto.randomUUID()});
      await command(open);
      assert.equal(created.length,0);
      await send(native,{type:"paired",grant});
      await command({...open,grant:crypto.randomUUID()});
      await command(make(a,{kind:"open_blank",label:"A",url:"https://example.test/private"}));
      assert.equal(created.length,0);
      await command(open);
      assert.deepEqual(reports().at(-1),{kind:"opened",delivery:open.delivery,tab:101});
      assert.equal(groups.get(tabs.get(101).groupId).title, "Navak · A");
      assert.equal(badgeTexts.at(-1), "●1");
      await command(open);
      const second = make(b,{kind:"open_blank",label:"B"});
      await command(second);
      await command(open);
      assert.deepEqual(created,[{url:"about:blank",active:false},{url:"about:blank",active:false}]);
      assert.equal(reports().at(-1).tab,101);
      assert.equal(groups.get(tabs.get(102).groupId).title, "Navak · B");
      assert.equal(badgeTexts.at(-1), "●2", "replayed opens do not increase the indicator");
      assert.deepEqual({...badgeColors}, {text:"#ffffff",background:"#1a73e8"}, "controlled tab count colors");
      const beforeCollision = reports().length;
      await command({...open,group:b});
      assert.equal(reports().length,beforeCollision);
      const groupB = tabs.get(102).groupId;
      tabs.get(101).groupId = groupB;
      await chrome.tabs.onUpdated.fire(101,{groupId:groupB,url:"https://example.test/private"});
      assert.deepEqual(reports().at(-1),{kind:"moved",tab:101,from:a,to:b});
      await command(make(a,{kind:"release_tab",tab:101}));
      assert.equal(saved.navak.owners["101"],b);
      await command(make(a,{kind:"release_group"}));
      assert.equal(saved.navak.owners["101"],b);
      await chrome.tabs.onRemoved.fire(102);
      assert.deepEqual(reports().at(-1),{kind:"closed",tab:102});
      const raced = crypto.randomUUID();
      blockCreate = Promise.withResolvers();
      const opening = command(make(raced,{kind:"open_blank",label:"racing"}));
      await new Promise(resolve => setImmediate(resolve));
      assert.equal(created.length,3);
      await command(make(raced,{kind:"release_group"}));
      blockCreate.resolve();
      await opening;
      assert.equal(saved.navak.owners["103"],undefined);
      assert.equal(tabs.get(103).groupId,-1);
      for (const method of ["navak.listTabs","Runtime.evaluate"]) {
        await send(native,{type:"cmd",id:7,method,session:b,params:{}});
      }
      assert(!native.sent.some(frame => ["event","res"].includes(frame.type)));
      assert(!JSON.stringify(reports()).includes("private"));
      await send(native,{type:"protective_stop",receipt:"native-tab-stop"});
      await command(make(b,{kind:"open_blank",label:"stale"}));
      assert.equal(created.length,3);
      assert.equal(saved.navak.owners["101"],undefined);
      assert.equal(groups.get(groupB).color,"grey");
      assert.equal(badgeTexts.at(-1), "■");
      assert.deepEqual({...badgeColors}, {text:"#ffffff",background:"#d93025"}, "stopped badge colors");
      assert.equal(tabs.size,3);
      assert(native.sent.some(frame => frame.type === "stop_applied" && frame.receipt === "native-tab-stop"));
      console.log("PASS: paired native tabs open in background, replay once, follow moves and release on Stop");
    } finally {
      blockCreate?.resolve();
      await native.onDisconnect.fire();
      saved = previous;
    }
  }

  {
    const before = saved;
    saved = {navak:{owners:{},groups:{},stopped:false}};
    const entered = Promise.withResolvers(), finish = Promise.withResolvers();
    const membership = new Map();
    let nextTab = 400, freshGroups = 0;
    await boot("two-native-opens-in-one-session", api => {
      api.tabs.create = async () => ({id:++nextTab});
      api.tabs.group = async ({groupId,tabIds:[tab]}) => {
        if (groupId === undefined) {
          groupId = 30 + ++freshGroups;
          if (freshGroups === 1) {entered.resolve();await finish.promise;}
        }
        membership.set(tab, groupId);
        return groupId;
      };
      api.tabs.get = async tab => ({id:tab,groupId:membership.get(tab)});
    });
    await chrome.runtime.onStartup.fire();
    const port = ports.at(-1), grant = crypto.randomUUID(), group = crypto.randomUUID();
    const open = () => ({type:"native_tab_command", command:{grant,group,delivery:crypto.randomUUID(),action:{kind:"open_blank",label:"one-session"}}});
    try {
      await send(port,{type:"welcome",proto:1,paired:false,native_pairing:true,native_tabs:true});
      await send(port,{type:"pair",code:"00998011",offer:grant});
      await popup("pairAllow",{code:"00998011",pairId:(await popup("status")).pairId});
      await send(port,{type:"paired",grant});
      const first = open(), second = open();
      const outstanding = send(port,first);
      await entered.promise;
      const other = send(port,second);
      await new Promise(resolve => setImmediate(resolve));
      finish.resolve();
      await Promise.all([outstanding,other]);
      const events=port.sent.filter(f=>f.type==="native_tab_report").map(f=>f.report.event);
      assert.deepEqual(events.filter(e=>e.kind==="opened").map(e=>e.delivery).sort(),
        [first.command.delivery, second.command.delivery].sort());
      assert.equal(freshGroups,1,"concurrent opens for the same session created two browser groups");
      assert.equal(membership.get(401),membership.get(402));
      assert.equal(saved.navak.owners["401"],group);
      assert.equal(saved.navak.owners["402"],group);
      console.log("PASS: concurrent opens share one native browser group");
    } finally {finish.resolve();await port.onDisconnect.fire();saved=before;}
  }
  {
    const startupRead = Promise.withResolvers();
    const remember = memory.set;
    let reads = 0, writes = 0;
    memory.get = () => { reads++; return startupRead.promise; };
    memory.set = async value => { writes++; await remember(value); };
    const before = ports.length;
    await boot("storage-read-retry");
    const stopped = popup("stop");
    startupRead.reject(new Error("fixture storage offline"));
    assert.match((await stopped).error, /storage offline/);
    assert.equal(ports.length, before);
    assert.equal(writes, 0);
    // Recover the original state, including unrelated metadata, from one fresh read.
    saved = {navak:{owners:{}, groups:{}, stopped:false, paired:true}};
    memory.get = async () => { reads++; return structuredClone(saved); };
    const [status] = await Promise.all([
      popup("status"), chrome.alarms.onAlarm.fire({name:RECONNECT_ALARM}),
    ]);
    assert.equal(reads, 2);
    assert.equal(ports.length, before + 1);
    const recovered = ports.at(-1);
    try {
      assert.equal(status.stopped, true);
      assert.equal(recovered.sent[0].stopped, true);
      assert.equal(saved.navak.paired, true);
      assert.equal(saved.navak.stopReason, "popup");
    } finally { await recovered.onDisconnect.fire(); }
    saved = {navak:{owners:{}, groups:{}, paired:true}};
    memory.get = async () => structuredClone(saved);
    memory.set = remember;
    console.log("PASS: a startup storage failure can be retried without losing a pending Stop");
  }
  await boot("before");
  await chrome.runtime.onStartup.fire();
  const first = ports.at(-1);
  let old;
  try {
    assert.equal((await popup("status")).stopped,false,"legacy snapshot without Stop");
    await send(first,{type:"welcome",proto:1,paired:true});
    await chrome.commands.onCommand.fire("stop-agent");
    old = await popup("status");
    assert.equal(typeof old.stopId,"string");
  } finally { await first.onDisconnect.fire(); }
  assert.equal(saved.navak.stopped,true);
  let release;
  memory.get = () => new Promise(resolve => { release = () => resolve(structuredClone(saved)); });
  const beforeBoot = ports.length;
  await boot("after");
  const waiting = popup("resume",{stopId:old.stopId});
  const alarm = chrome.alarms.onAlarm.fire({name:RECONNECT_ALARM});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(ports.length,beforeBoot,"connected before storage was read");
  release();
  await alarm;
  assert.equal((await waiting).stopped,true,"a popup from the retired worker resumed control");
  const restarted = ports.at(-1);
  assert.equal(restarted.sent[0].stopped,true);
  assert.equal(typeof restarted.sent[0].stop_id,"string");
  await restarted.onDisconnect.fire();
  await chrome.alarms.onAlarm.fire({name:RECONNECT_ALARM});
  const active = ports.at(-1);
  const probe = {type:"cmd",id:"probe",session:"fixture",method:"navak.listTabs"};
  try {
    const beforePair = await popup("status");
    assert.equal((await popup("resume",{stopId:beforePair.stopId})).stopped,true);
    assert(!active.sent.some(m => m.type === "resume"));
    await send(active,{type:"welcome",proto:1,paired:true,owner_link:"current-connection"});
    assert.equal((await popup("resume",{stopId:beforePair.stopId})).stopped,true);
    await send(restarted,{type:"resume"});
    await send(active,{type:"resume"});
    await send(active,probe);
    assert.equal(results(active).at(-1).error.code,"stopped_by_user");
    assert.equal((await popup("status")).stopReason,"shortcut");
    const current = await popup("status");
    await chrome.runtime.onMessage.fire({kind:"resume",stopId:current.stopId},{
      id:chrome.runtime.id, url:chrome.runtime.getURL("popup.html.old"),
    },() => assert.fail("accepted a different extension document"));
    assert.equal((await popup("status")).stopped,true);
    const persist = memory.set;
    memory.set = async () => { throw new Error("fixture write failure"); };
    assert((await ownerResume()).error);
    await send(active,probe);
    assert.equal(results(active).at(-1).error.code,"stopped_by_user");
    memory.set = persist;
    const deliverToHost = active.postMessage;
    active.postMessage = () => { throw new Error("closing native port"); };
    assert.equal((await ownerResume()).stopped,true);
    assert.equal(saved.navak.stopped,true);
    active.postMessage = deliverToHost;
    assert.equal((await ownerResume()).stopped,false);
    assert.deepEqual(active.sent.filter(m => m.type === "resume"), [
      {type:"resume",by:"owner",stop_id:current.stopId,owner_link:"current-connection"},
    ]);
    await send(active,probe);
    assert.equal(results(active).at(-1).ok,true);
    assert.equal(saved.navak.stopped,false);
    await popup("stop");
    const stale = active.sent.at(-1).stop_id;
    await popup("stop");
    const newest = active.sent.at(-1).stop_id;
    assert.notEqual(stale,newest);
    await send(active,{type:"stop_guard",stop_id:stale,owner_link:"retired"});
    assert.equal((await popup("resume",{stopId:newest})).stopped,true);
    await send(active,{type:"stop_guard",stop_id:newest,owner_link:"fresh"});
    assert.equal((await ownerResume()).stopped,false);
    assert.equal(active.sent.at(-1).owner_link,"fresh");
    await popup("stop");
    await send(active,{type:"stop_guard",stop_id:active.sent.at(-1).stop_id,owner_link:"before-repair"});
    let wroteResume, finishResume;
    const writing = new Promise(resolve => { wroteResume = resolve; });
    const finish = new Promise(resolve => { finishResume = resolve; });
    memory.set = async snapshot => {
      if (!snapshot.navak.stopped) { wroteResume(); await finish; }
      await persist(snapshot);
    };
    const seen = active.sent.length;
    const saving = ownerResume();
    await writing;
    const rePair = send(active,{type:"pair",code:"4321"});
    finishResume();
    assert.equal((await saving).stopped,true);
    await rePair;
    assert.equal(saved.navak.stopped,true);
    assert(!active.sent.slice(seen).some(m => m.type === "resume"));
  } finally { await active.onDisconnect.fire(); }
  saved = {navak:{owners:{},groups:{},paired:true}};
  memory.get = async () => structuredClone(saved);
  memory.set = async value => { saved = structuredClone(value); };
  await boot("metadata");
  await chrome.runtime.onStartup.fire();
  const metadataPort = ports.at(-1);
  try { await checkNegotiatedDeliveries(metadataPort); }
  finally { await metadataPort.onDisconnect.fire(); }
  console.log("PASS: negotiated deliveries at 1 and 8 MiB, Stop, reconnection and EOF");
  saved.navak.stopped = null;
  memory.get = async () => structuredClone(saved);
  await boot("malformed");
  try {
    assert.equal((await popup("status")).stopped,true,"unclear decision treated as consent");
  } finally { await ports.at(-1).onDisconnect.fire(); }
  saved = {navak:{owners:{}, groups:{}, stopped:false}};
  await boot("ownership");
  await chrome.runtime.onStartup.fire();
  const ownershipPort = ports.at(-1);
  try { await checkTabOwnership(ownershipPort); }
  finally { await ownershipPort.onDisconnect.fire(); }

  saved = {navak:{owners:{41:"alpha",42:"alpha",43:"beta",44:"gamma"},
    groups:{alpha:{groupId:11,title:"Alpha"},beta:{groupId:12,title:"Beta"},
      gamma:{groupId:13,title:"Gamma"},delta:{groupId:13,title:"Delta"}},stopped:false}};
  const groups = new Map([[41,11], [42,11], [43,12], [44,13]]);
  const liveGroups = new Map([
    [11,{id:11,color:"blue",title:"Navak · Alpha"}], [12,{id:12,color:"grey",title:"Navak · Beta"}],
    [13,{id:13,color:"blue",title:"Navak · Gamma"}],
  ]);
  const lookups = [], removals = [];
  function configure(api) {
    api.tabGroups.get = async id => structuredClone(liveGroups.get(id));
    api.tabGroups.update = async (id, changes) => Object.assign(liveGroups.get(id), changes);
    api.tabs.get = async id => {
      lookups.push(id);
      return {id,groupId:groups.get(id),url:"about:blank"};
    };
    api.tabs.remove = async id => { removals.push(id); };
    api.debugger.detach = async () => {};
  }
  await boot("before-failed-handover", configure);
  await chrome.runtime.onStartup.fire();
  const persist = memory.set;
  try {
    groups.set(41,-1);
    memory.set = async () => { throw Error("storage unavailable"); };
    await assert.rejects(chrome.tabs.onUpdated.fire(41,{groupId:-1}), /storage unavailable/);
    assert.equal(saved.navak.owners[41],"alpha");
  } finally {
    memory.set = persist;
    await ports.at(-1).onDisconnect.fire();
  }
  await boot("after-failed-handover", configure);
  await chrome.runtime.onStartup.fire();
  const restored = ports.at(-1);
  try {
    await send(restored,{type:"welcome",proto:1,paired:true});
    lookups.length = 0;
    await send(restored,{type:"cmd",id:1,session:"alpha",method:"navak.closeTab",tab:41});
    assert.equal(results(restored).at(-1).error?.code,"tab_not_owned","revoked tab restored from stale storage");
    await send(restored,{type:"cmd",id:6,session:"gamma",method:"navak.closeTab",tab:44});
    assert.equal(results(restored).at(-1).error?.code,"tab_not_owned","ambiguous group restored");
    assert.deepEqual(removals,[]);
    await send(restored,{type:"cmd",id:2,session:"alpha",method:"navak.listTabs"});
    assert.deepEqual(results(restored).at(-1).result.tabs.map(item => item.tab),[42]);
    assert.deepEqual(lookups,[42]);
    memory.set = async () => { throw Error("release save failed"); };
    await send(restored,{type:"cmd",id:3,session:"alpha",method:"navak.releaseSession"});
    assert.equal(results(restored).at(-1).error?.message,"release save failed");
    assert.equal(saved.navak.owners[42],"alpha");
    assert.equal(liveGroups.get(11).color,"grey");
  } finally {
    memory.set = persist;
    await restored.onDisconnect.fire();
  }
  await boot("after-failed-release", configure);
  await chrome.runtime.onStartup.fire();
  const released = ports.at(-1);
  try {
    await send(released,{type:"welcome",proto:1,paired:true});
    lookups.length = 0;
    await send(released,{type:"cmd",id:4,session:"alpha",method:"navak.closeTab",tab:42});
    assert.equal(results(released).at(-1).error?.code,"tab_not_owned");
    await send(released,{type:"cmd",id:5,session:"beta",method:"navak.listTabs"});
    assert.deepEqual(results(released).at(-1).result.tabs.map(item => item.tab),[43]);
    assert.deepEqual(lookups,[43]);
    await checkRegisteredNativePair(released);
  } finally { await released.onDisconnect.fire(); }
  console.log("PASS: worker restart checks membership and release marks after failed storage writes");
} finally {
  rmSync(scratch,{recursive:true,force:true});
}
console.log("PASS: legacy state, worker restart, delayed storage, stale popup, retry, failed save, owner resume");

await import("./test-firefox-bridge.mjs");

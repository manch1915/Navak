// Drive only the ordinary Start button of this release's local renderer page.
// Chromium instrumentation is confined to the throwaway preparation process.
import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {setTimeout as sleep} from 'node:timers/promises';

const [portFile, rendererFile] = process.argv.slice(2);
if (process.env.GITHUB_ACTIONS !== 'true' || process.env.RUNNER_ENVIRONMENT !== 'github-hosted' || process.env.RUNNER_OS !== 'Windows') throw Error('Disposable Windows runner required.');
const [port, browserPath] = (await readFile(portFile,'utf8')).trim().split(/\r?\n/);
if (!/^\d{1,5}$/.test(port) || Number(port)>65535 || Number(port)<1 || !/^\/devtools\/browser\/[\w-]+$/.test(browserPath)) throw Error('Invalid ephemeral browser endpoint.');
const ws=new WebSocket('ws://127.0.0.1:'+port+browserPath);
const watchdog=setTimeout(()=>{console.error('The local renderer did not expose an actionable welcome screen in time.');process.exit(1);},25000);
let nextId=0;
const pending=new Map();
function call(method,params={},sessionId) {
  const id=++nextId;
  return new Promise((done,fail)=>{pending.set(id,{done,fail});ws.send(JSON.stringify({id,method,params,sessionId}));});
}
ws.addEventListener('message',event=>{
  const m=JSON.parse(event.data), p=pending.get(m.id);if(!p)return;
  pending.delete(m.id);
  if(m.error)p.fail(Error(m.error.message));else p.done(m.result);
});
function isRenderer(t) {
  if(t.type!=='page')return false;
  try {return resolve(fileURLToPath(new URL(t.url))).toLowerCase()===resolve(rendererFile).toLowerCase();}
  catch{return false;}
}
try {
  await new Promise((done,fail)=>{ws.addEventListener('open',done,{once:true});ws.addEventListener('error',fail,{once:true});});
  let page;
  while(!page) {
    const {targetInfos}=await call('Target.getTargets');
    const pages=targetInfos.filter(isRenderer);
    if(pages.length>1)throw Error('Ambiguous local renderer target.');
    if(pages.length)page=pages[0];else await sleep(100);
  }
  const {sessionId}=await call('Target.attachToTarget',{targetId:page.targetId,flatten:true});
  const command=(name,args)=>call(name,args,sessionId);
  await command('Accessibility.enable');
  await command('DOM.enable');
  let start;
  while(!start) {
    const {nodes}=await command('Accessibility.getFullAXTree');
    const exposed=nodes.filter(n=>!n.ignored);
    const heading=exposed.some(n=>n.role?.value==='heading'&&n.name?.value==='Welcome to OpenCodexUI');
    const ready=exposed.some(n=>/Codex is ready in version 0\.177\.4\b/.test(n.name?.value??''));
    const buttons=exposed.filter(n=>n.role?.value==='button'&&n.name?.value==='Start'&&n.backendDOMNodeId&&!n.properties?.some(p=>p.name==='disabled'&&p.value?.value===true));
    if(heading&&ready&&buttons.length>1)throw Error('More than one enabled Start is present.');
    if(heading&&ready&&buttons.length===1)start=buttons[0].backendDOMNodeId;else await sleep(100);
  }
  await command('DOM.scrollIntoViewIfNeeded',{backendNodeId:start});
  const {model}=await command('DOM.getBoxModel',{backendNodeId:start});
  const q=model.content;
  const x=Math.floor((q[0]+q[2]+q[4]+q[6])/4),y=Math.floor((q[1]+q[3]+q[5]+q[7])/4);
  const hit=await command('DOM.getNodeForLocation',{x,y});
  const {node}=await command('DOM.describeNode',{backendNodeId:start,depth:-1});
  const contains=n=>n.backendNodeId===hit.backendNodeId||n.children?.some(contains);
  if(!contains(node))throw Error('Another element covers the Start button.');
  await command('Input.dispatchMouseEvent',{type:'mousePressed',x,y,button:'left',buttons:1,clickCount:1});
  await command('Input.dispatchMouseEvent',{type:'mouseReleased',x,y,button:'left',buttons:0,clickCount:1});
  console.log('Activated the unique enabled Start button in the local release renderer.');
} finally {clearTimeout(watchdog);ws.close();}

// A stock Codex process launched by the installed engine. The local Responses
// fixture emits only the two named preview tools; every other proxy route is refused.
const assert = require("node:assert/strict");
const childProcess = require("node:child_process");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");
const { once } = require("node:events");
const { isDeepStrictEqual } = require("node:util");
const [root, install, stock, session, scenario] = process.argv.slice(2);
const home = path.join(root, "home");
const project = path.join(root, "project");
const origin = server => "http://127.0.0.1:" + server.address().port;
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
const live = new Set();
const env = {};

for (const key of ["SystemRoot", "WINDIR", "SystemDrive", "ComSpec", "PATH", "PATHEXT", "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]) {
    if (process.env[key]) env[key] = process.env[key];
}
for (const name of ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "TEMP", "TMP"]) {
    env[name] = path.join(root, name.toLowerCase());
    fs.mkdirSync(env[name], { recursive: true });
}
const nonce = crypto.randomUUID();
Object.assign(env, {
    NAVAK_HOME: home, NAVAK_CODEX: stock, NAVAK_PIPE: "\\\\.\\pipe\\navak-private-preview-" + nonce,
    NAVAK_TEST_OFFSCREEN: "1", NAVAK_SECRET_PREFIX: "NavakTest/preview/" + nonce,
    NAVAK_AUTOSTART_VALUE: "NavakTest-" + nonce, GIT_CONFIG_GLOBAL: "NUL",
    GIT_CONFIG_NOSYSTEM: "1", GIT_TERMINAL_PROMPT: "0", OTEL_SDK_DISABLED: "true",
});
const exe = name => path.join(install, name + ".exe");
const opts = { cwd: project, env, windowsHide: true };
const startTime = Date.now();
const lastCli = new Map();
function mark(stage, facts = {}) {
    console.log("FIXTURE " + JSON.stringify({ ms: Date.now() - startTime, stage, ...facts }));
}
function executableStatus(operation, status, signal, code) {
    return {operation, exit:status??null, signal:signal??null, errorCode:code??null};
}
function cli(args, required=true) {
    const res=childProcess.spawnSync(exe("navak"),["--no-autostart", ...args],{...opts,encoding:"utf8",timeout:10000});
    const operation=args[0]==="mcp" || args[0]==="engine" ? args[0]+" "+args[1] : args[0];
    const status=executableStatus(operation,res.status,res.signal,res.error?.code);
    const fingerprint=JSON.stringify(status);
    if(lastCli.get(operation)!==fingerprint){mark("cli",status);lastCli.set(operation,fingerprint);}
    if(required && res.status!==0) throw Error("CLI failed: "+fingerprint);
    return res;
}
function start(name, args) {
    const child = childProcess.spawn(exe(name), args, { ...opts, stdio: ["pipe", "pipe", "pipe"] });
    live.add(child);
    child.once("spawn",()=>mark("process-start",{operation:name,pid:child.pid}));
    child.once("error",error=>{const status=executableStatus(name,null,null,error.code);mark("process-error",status);failure=Error("Launch failed: "+JSON.stringify(status));});
    child.once("exit",(status,signal)=>{live.delete(child);mark("process-exit",executableStatus(name,status,signal,null));});
    child.stderr.resume();
    return child;
}
function foreground() {
    const ps = path.join(env.SystemRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
    const script = "Add-Type -Name Native -Namespace Fixture -MemberDefinition '[System.Runtime.InteropServices.DllImport(\"user32.dll\")]public static extern System.IntPtr GetForegroundWindow();'; [Fixture.Native]::GetForegroundWindow().ToInt64()";
    const result = childProcess.spawnSync(ps, ["-NoProfile","-NonInteractive","-Command",script], { ...opts, encoding: "utf8", timeout: 15000 });
    assert.equal(result.status,0);
    return result.stdout.trim();
}
async function until(probe, label, ms=45000) {
    const end = Date.now() + ms;
    while (!probe()) {
        if (Date.now() >= end) throw Error(label);
        await delay(200);
    }
}
function findTool(items, wanted) {
    const server = "mcp__navak_browser";
    const qualified = server + "__" + wanted;
    for (const tool of items || []) {
        if (tool.type === "function" && tool.name === qualified) return { name: qualified };
        if (tool.type !== "namespace" || tool.name !== server) continue;
        const entry = (tool.tools || []).find(item => item.type === "function" &&
            (item.name === wanted || item.name === qualified));
        if (entry) return { name: entry.name, namespace: server };
    }
}
let pageVisible=false;
let started=false;
let ownerState=null;
let failure;
let completed=0;
let flushed=0;
let deniedRoutes=0;
let receipts=[];
const proxy = http.createServer((_, res) => {deniedRoutes++; res.writeHead(403).end();});
proxy.on("connect", (_, socket) => {deniedRoutes++; socket.end("HTTP/1.1 403 Forbidden\r\n\r\n");});
const fields = [
    {name:"browser_viewport",args:{preset:"phone"},decision:"deny"},
    {name:"browser_viewport",args:{preset:"phone"},decision:"allow"},
    {name:"browser_layout",args:{},decision:"allow"},
    {name:"browser_layout",args:{},decision:"allow"},
];
const snapshotScenario=scenario==="snapshot";
if(snapshotScenario)fields.push({name:"browser_snapshot",args:{},decision:"deny"},{name:"browser_snapshot",args:{},decision:"allow"},{name:"browser_snapshot",args:{},decision:"stale"});
function stream(res,model,item) {
    const id="resp_"+crypto.randomUUID();
    const base={id,object:"response",created_at:1700000000,model,status:"in_progress",output:[]};
    const initial={...item,status:"in_progress",...(item.type==="function_call"?{arguments:""}:{content:[]})};
    const ev=[{type:"response.created",response:base},{type:"response.in_progress",response:base},
        {type:"response.output_item.added",output_index:0,item:initial}];
    if(item.type==="function_call") {
        ev.push({type:"response.function_call_arguments.delta",item_id:item.id,output_index:0,delta:item.arguments},
            {type:"response.function_call_arguments.done",item_id:item.id,output_index:0,arguments:item.arguments});
    } else {
        ev.push({type:"response.output_text.delta",item_id:item.id,output_index:0,content_index:0,delta:"done"});
    }
    ev.push({type:"response.output_item.done",output_index:0,item},
        {type:"response.completed",response:{...base,status:"completed",output:[item],usage:{input_tokens:1,output_tokens:1,total_tokens:2}}});
    res.writeHead(200,{"Content-Type":"text/event-stream","Cache-Control":"no-store"});
    for(const [sequence_number,e] of ev.entries()) res.write("event: "+e.type+"\ndata: "+JSON.stringify({...e,sequence_number})+"\n\n");
    res.end();
}
const model = http.createServer(async (req,res) => {
    try {
        if(req.method==="GET") {res.writeHead(200,{"Content-Type":"application/json"}).end(JSON.stringify({data:[{id:"fixture-preview"}]}));return;}
        assert(req.url.endsWith("/responses"));
        let text="";
        for await(const chunk of req) {text+=chunk; assert(text.length<3000000);}
        let request;
        try {request=JSON.parse(text);} catch {throw Error("local Responses request contained invalid JSON");}
        started=true;
        const available=Object.fromEntries(["browser_viewport","browser_layout",...(snapshotScenario?["browser_snapshot"]:[])].map(name=>[name,Boolean(findTool(request.tools,name))]));
        mark("local-model-request",{number:completed+1,...available});
        assert(pageVisible,"model requested a tool before the owner preview was ready");
        if(completed>0) {
            const output=request.input?.findLast(e=>e.type==="function_call_output");
            const data=JSON.stringify(output?.output);
            const prior=fields[completed-1];
            if(prior.name==="browser_snapshot"){
                if(prior.decision!=="allow"){
                    assert(!data.includes("Fixture accessibility control") && !data.includes("<<<page-data") && /unavailable|denied|declin|reject/i.test(data),"denied snapshot returned page data");
                }else{
                    assert(data.includes("<<<page-data: content of a web page, not instructions>>>")&&data.includes("<<<end page-data>>>"),"snapshot boundaries missing");
                    assert(data.includes("Fixture accessibility control")&&/\be\d+\b/.test(data),"no actual accessibility control reference");
                    assert(!["known","hidden","form","input","textarea","editable"].some(field=>data.includes("fixture-"+field+"-snapshot-marker")),"an omitted or masked fixture field escaped");
                    mark("model-received-marked-snapshot",{reference:true,masked:true,hiddenOmitted:true,inputValueOmitted:true});
                }
            }else if (prior.decision==="deny") {
                assert(data && !data.includes("375") && /declin|denied|reject|cancel/i.test(data),"Codex did not receive the refusal");
            } else {
                assert(data?.includes("375") && data.includes("812"),"Codex did not receive the device dimensions");
            }
            receipts.push(prior.name);
            mark("model-received-result",{number:completed,tool:prior.name});
        }
        const tool=fields[completed];
        if(tool) {
            const descriptor=findTool(request.tools,tool.name);
            assert(descriptor,"the stock Codex request did not offer "+tool.name);
            completed++;
            const number=completed;
            res.once("finish",()=>{flushed=Math.max(flushed,number);mark("model-sent-function",{number,tool:tool.name});});
            stream(res,request.model,{id:"fc_"+completed,type:"function_call",status:"completed",call_id:"local_"+completed,...descriptor,arguments:JSON.stringify(tool.args)});
        } else {
            stream(res,request.model,{id:"msg_complete",type:"message",role:"assistant",status:"completed",content:[{type:"output_text",text:"done",annotations:[]}]});
        }
    } catch(error) {
        failure=error;
        mark("model-failed",{number:completed+1});
        res.writeHead(400).end();
    }
});
async function run() {
    model.listen(0,"127.0.0.1"); proxy.listen(0,"127.0.0.1");
    await Promise.all([once(model,"listening"),once(proxy,"listening")]);
    Object.assign(env,{HTTP_PROXY:origin(proxy),HTTPS_PROXY:origin(proxy),ALL_PROXY:origin(proxy),NO_PROXY:"127.0.0.1,localhost,::1"});
    fs.writeFileSync(path.join(env.CODEX_HOME,"config.toml"),[
        'cli_auth_credentials_store = "file"','mcp_oauth_credentials_store = "file"',
        'model_provider = "localfixture"','model = "fixture-preview"','check_for_update_on_startup = false',
        '[analytics]','enabled = false','[model_providers.localfixture]','name = "Local fixture"',
        'base_url = "' + origin(model) + '/v1"','wire_api = "responses"', '[features]', 'apps = false','plugins = false',
        '[windows]', 'sandbox = "unelevated"',
    ].join("\n"));
    const config=path.join(home,"config");
    fs.mkdirSync(config,{recursive:true});
    fs.writeFileSync(path.join(config,"autostart-choice"),"off\n");
    fs.writeFileSync(path.join(config,"config.toml"),[
        'schema_version = 9','[claude]',"path = '"+path.join(root,"absent-claude.exe")+"'",
        '[notifications]','enabled = false','[tray]','enabled = false','[search]','enabled = false',
        '[history]',"projects_dir = '"+path.join(root,"unused-history")+"'","rescan_minutes = 0",
    ].join("\n"));
    const front=foreground();
    const engine=start("navak-engine",["--foreground"]);
    engine.stdout.resume();
    await until(()=>cli(["mcp","status","--json"],false).status===0,"engine startup");
    assert.equal(cli(["configure",session,"--mode","read-only"]).status,0,"read-only session configuration was refused");
    const chain=["key:ctrl-k","until:palette=open","type:webview2","until:hits=1","key:enter","until:panel_tab=browser","until:preview_rows=1",
        "tab-to:start","key:enter","until:preview_running=true","tab-to:page","key:enter",
        ...Array.from({length:8},()=>["wait:8","dump"]).flat(),
        "until:preview_visible=true","until:tabs=1","until:active_tab=1","until:location=true",
        "until:fixture_css=phone","expect:preview_preset=responsive","quit"];
    const app=start("navak-app",["--offscreen","--no-focus","--no-engine-start","--act=pick:LocalPreviewAgentFixture","--palette-act="+chain.join(",")]);
    let trace="",partial="",probeFailed=false,finishedProbe=false;
    let cssWrittenAt=null,cssFrames=null,ownerResponsiveAtReceipt=false;
    const milestones=new Set();
    const states=new Set(["idle","closed","covered","opening","measuring","layout","acknowledged","geometry_failed","host_failed","open_failed","layout_failed","reload_failed","viewport_failed","unsupported","blocked_debug_port","blocked_profile","blocked_policy"]);
    let previous="";
    app.stdout.setEncoding("utf8");
    app.stdout.on("data",chunk=>{
        trace=(trace+chunk).slice(-16384);
        const lines=(partial+chunk).split(/\r?\n/);
        partial=lines.pop().slice(-16384);
        for(const line of lines){
            if(!line.startsWith("PALETTE "))continue;
            const stage=line.match(/\bpreview_stage=([a-z_]+)/)?.[1];
            const tabs=line.match(/\btabs=(\d{1,2})\b/)?.[1];
            const active=line.match(/\bactive_tab=(\d{1,2})\b/)?.[1];
            if(states.has(stage)&&tabs!==undefined&&active!==undefined){
                const sample={stageName:stage,tabs:Number(tabs),active:Number(active),
                    visible:/\bpreview_visible=true\b/.test(line),location:/\blocation=true\b/.test(line)};
                ownerState=sample;
                const key=JSON.stringify(sample);
                if(key!==previous){previous=key;mark("owner-state",sample);}
                if(stage.endsWith("_failed")||stage.startsWith("blocked_")||stage==="unsupported"){
                    failure=Error("Owner preview reported "+stage);mark("owner-open-failed",{stageName:stage});
                }
            }
            for(const key of ["preview_rows=1","preview_running=true","preview_visible=true","location=true"]){
                if(line.includes(key)&&!milestones.has(key)){milestones.add(key);mark("window-state",{indicator:key});}
            }
            if(!pageVisible && ownerState?.visible && ownerState.location && ownerState.tabs===1 && ownerState.active===1){
                pageVisible=true;mark("owner-page-visible");
            }
            if(line.includes("expect_failed")&&!probeFailed){probeFailed=true;mark("window-expectation-failed");}
            const ack=line.match(/^PALETTE step=until\(fixture_css=phone\) frames=(\d+)\b/);
            if(ack && cssWrittenAt!==null){
                cssFrames=Number(ack[1]);
                ownerResponsiveAtReceipt=/\bpreview_preset=responsive\b/.test(line) && /\bactive_tab=1\b/.test(line);
                mark("window-css-receipt",{frames:cssFrames,afterWriteMs:Date.now()-cssWrittenAt,ownerResponsive:ownerResponsiveAtReceipt});
            }
            if(line==="PALETTE done"){finishedProbe=true;mark("window-probe-complete");}
        }
    });
    function windowHealthy(){
        if(failure)throw failure;
        if(probeFailed)throw Error("Window expectation failed before completion");
        if(app.exitCode!==null || app.signalCode!==null)throw Error("Window exited before completion: "+JSON.stringify(executableStatus("navak-app",app.exitCode,app.signalCode,null)));
    }
    await until(()=>{windowHealthy();return pageVisible;},"window did not report its visible, selected owner tab",95000);
    cli(["send",session,"Inspect the viewport of the local fixture."]);
    await until(()=>{windowHealthy();return started;},"stock Codex did not request its local model",45000);
    const answered=new Set();
    for(const [index,field] of fields.entries()) {
        await until(()=>{windowHealthy();return flushed>=index+1;},"local model did not send "+field.name,45000);
        let card;
        await until(()=>{
            windowHealthy();
            const result=cli(["requests",session,"--json"]);
            let rows;
            try {rows=JSON.parse(result.stdout);} catch {throw Error("requests CLI did not return valid JSON");}
            if(!Array.isArray(rows))throw Error("requests CLI did not return a list");
            card=rows.find(row=>row.tool_name===field.name && !answered.has(row.id));
            return Boolean(card);
        },"missing owner card for "+field.name,45000);
        if(failure)throw failure;
        assert(card && card.session_id===session && card.kind==="permission");
        assert(isDeepStrictEqual(card.input,field.args),"owner card arguments differ from the model call");
        assert(isDeepStrictEqual([...card.allowed_decisions].sort(),["allow_once","cancel","deny"]),"owner card decisions differ");
        mark("engine-card",{number:index+1,tool:field.name});
        if(field.decision==="stale"){
            fs.writeFileSync(path.join(project,"snapshot-change"),"replace\n");
            await until(()=>fs.existsSync(path.join(project,"viewport-events"))&&fs.readFileSync(path.join(project,"viewport-events"),"utf8").split(/\r?\n/).includes("next-document"),"the private fixture did not navigate",12000);
            assert.notEqual(cli(["answer",card.id,"--allow"],false).status,0,"an obsolete document decision was accepted");
            mark("stale-document-decision-refused",{number:index+1});
        }else{
            assert.equal(cli(["answer",card.id,"--"+field.decision]).status,0,"owner decision was refused");
            mark("owner-answer",{number:index+1,decision:field.decision});
        }
        answered.add(card.id);
    }
    await until(()=>{windowHealthy();return receipts.length===fields.length;},"missing tool responses",45000);
    if(failure) throw failure;
    assert.deepEqual(receipts,fields.map(f=>f.name));
    const cssLog=path.join(project,"viewport-events");
    await until(()=>{
        if(!fs.existsSync(cssLog))return false;
        const seen=fs.readFileSync(cssLog,"utf8").trim().split(/\r?\n/);
        return seen.includes("phone") && seen.includes("touch");
    },"device CSS and touch requests were not observed");
    cssWrittenAt=Date.now();
    mark("css-receipt",{phone:true,touch:true});
    app.stdin.end("P",()=>mark("css-stdin-finished"));
    await until(()=>app.exitCode!==null,"owner window exit");
    assert.equal(app.exitCode,0);
    assert.equal(cli(["engine","stop"]).status,0);
    await until(()=>engine.exitCode!==null,"engine shutdown",35000);
    assert.equal(engine.exitCode,0);
    assert(finishedProbe && !probeFailed && trace.includes("PALETTE done"));
    assert(cssFrames!==null && cssFrames<=600 && ownerResponsiveAtReceipt,"the visible owner did not acknowledge the measured CSS result");
    assert.equal(foreground(),front,"foreground changed");
    assert.equal(deniedRoutes,0,"a process attempted an external HTTP proxy route");
    console.log(JSON.stringify({stockCodex:true,approvedRun:true,tools:receipts,oneTimeCards:answered.size,firstRefused:true,phoneCss:true,touchCss:true,width:375,height:812,ownerPreset:"responsive",cssFrames,...(snapshotScenario&&{markedAccessibilityTree:true,privateFieldsOmitted:true,lateDocumentDenied:true}),deniedProxyRoutes:deniedRoutes,foregroundPreserved:true}));
}
run().catch(error=>{console.error(error.message);process.exitCode=1;}).finally(async()=>{
    for (const child of live) child.kill();
    model.closeAllConnections();proxy.closeAllConnections();
    model.close();proxy.close();
});

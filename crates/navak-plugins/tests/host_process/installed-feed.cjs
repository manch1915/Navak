// Exercise the installed owner CLI and engine against two synthetic Codex transcripts.
const fs = require("node:fs");
const path = require("node:path");
const cp = require("node:child_process");
const net = require("node:net");
const {randomUUID} = require("node:crypto");
const assert = require("node:assert/strict");

const [dir, bin, mode = "read"] = process.argv.slice(2);
const sending = mode === "send";
const rows = JSON.parse(fs.readFileSync(path.join(dir, "rows.json"), "utf8"));
const pipe = "\\\\.\\pipe\\navak-plugin-feed-" + randomUUID();
const env = {};
for (const key of ["SystemRoot","WINDIR","SystemDrive","COMSPEC","PATH","PATHEXT","ProgramFiles","ProgramW6432"]) {
    if (process.env[key]) env[key] = process.env[key];
}
for (const key of ["USERPROFILE","HOME","APPDATA","LOCALAPPDATA","CODEX_HOME","CLAUDE_CONFIG_DIR","TEMP","TMP"]) {
    env[key] = path.join(dir,"profile",key);
    fs.mkdirSync(env[key],{recursive:true});
}
Object.assign(env, {
    NAVAK_HOME:path.join(dir,"home"), NAVAK_PIPE:pipe, NAVAK_ENGINE:path.join(bin,"navak-engine.exe"),
    NAVAK_TEST_OFFSCREEN:"1", NAVAK_CODEX:path.join(dir,"absent.exe"),
    NAVAK_AUTOSTART_VALUE:"NavakTest-feed-"+randomUUID(), NAVAK_SECRET_PREFIX:"NavakTest/feed-"+randomUUID()+"/",
    GIT_CONFIG_GLOBAL:"NUL", GIT_CONFIG_NOSYSTEM:"1", GIT_TERMINAL_PROMPT:"0",
});
const disabledClaude = path.join(dir,"absent.exe").replaceAll("\\","/");
if (sending) {
    env.NAVAK_CODEX=path.join(dir,"codex-fixture.exe");
    fs.copyFileSync(path.join(bin,"examples","fake_codex.exe"),env.NAVAK_CODEX);
}
const history = path.join(dir,"empty-history");
fs.mkdirSync(history);
fs.writeFileSync(path.join(env.NAVAK_HOME,"config/config.toml"), [
    "schema_version = 4","[claude]","path = "+JSON.stringify(disabledClaude),"[history]",
    "projects_dir = "+JSON.stringify(history),"rescan_minutes = 0","[search]","enabled = false",
    "[notifications]","enabled = false","[tray]","enabled = false","[remote]","enabled = false",
].join("\n"));
const secret = "private-legacy-value";
for (const row of sending ? [] : rows) {
    const day = new Date(row.created).toISOString().slice(0,10);
    const dateDir = path.join(env.CODEX_HOME,"sessions",...day.split("-"));
    fs.mkdirSync(dateDir,{recursive:true});
    const message = (role,text) => ({type:"response_item",payload:{type:"message",role,content:[{type:"output_text",text}]}});
    const events = [
        {type:"session_meta",payload:{id:row.thread,cwd:row.cwd,source:"cli"}},
        message("developer","synthetic private control text"),
        {type:"response_item",payload:{type:"function_call_output",output:"synthetic private tool output"}},
        message("assistant",row.text+" password="+secret),
    ];
    fs.writeFileSync(path.join(dateDir,"rollout-"+day+"T00-00-00-"+row.thread+".jsonl"),events.map(v=>JSON.stringify(v)).join("\n")+"\n");
}
const delay = ms => new Promise(ok=>setTimeout(ok,ms));
const call = (...args) => cp.spawnSync(path.join(bin,"navak.exe"),["--no-autostart",...args],
    {env,cwd:dir,windowsHide:true,encoding:"utf8",timeout:25000});
const plugin = (...args) => {
    const response = call("plugins",...args,"--json");
    assert.equal(response.status,0,"plugin "+args[0]+" failed");
    return JSON.parse(response.stdout);
};
async function run() {
    const log = fs.openSync(path.join(dir,"engine.log"),"a");
    const engine = cp.spawn(env.NAVAK_ENGINE,["--foreground"],{env,cwd:dir,windowsHide:true,stdio:["ignore",log,log]});
    fs.closeSync(log);
    const exited = new Promise((ok,no)=>{engine.once("error",no);engine.once("exit",ok);});
    try {
        const deadline = Date.now()+30000;
        for (;;) {
            const ready = await new Promise(ok=>{
                const socket=net.connect(pipe);
                socket.once("connect",()=>{socket.destroy();ok(true);});
                socket.once("error",()=>ok(false));
            });
            if (ready) break;
            assert(Date.now()<deadline && engine.exitCode===null,"engine unavailable");
            await delay(70);
        }
        const file=path.join(dir,"fixture.navakplugin");
        const peek=plugin("inspect",file).plugin;
        assert.deepEqual(peek.operations,[sending ? "send-to-session" : "read-session"]);
        const installed=plugin("install",file,"--review",peek.review).plugin;
        const render=(panel,review,session)=>["render-panel","palette",panel,"--review",review,...(session?["--session",session]:[])];
        assert.notEqual(call("plugins",...render("count",installed.review,rows[0].session)).status,0);
        const active=plugin("enable","palette","--review",installed.review).plugin;
        if (sending) {
            const {DatabaseSync} = require("node:sqlite");
            const db = new DatabaseSync(path.join(env.NAVAK_HOME,"data","navak.db"),{readOnly:true});
            const queue = () => db.prepare("SELECT session_id,text,status FROM queue_items ORDER BY id").all();
            const command = ["run-command","palette","check","--review",active.review];
            try {
                assert.equal(plugin(...render("count",active.review,rows[0].session)).panel.root.text,"denied");
                assert.notEqual(call("plugins",...command).status,0);
                assert.equal(queue().length,0);
                assert.equal(plugin(...command,"--session",rows[0].session).kind,"command_finished");
                const end=Date.now()+30000;
                while (queue()[0]?.status!=="done" && Date.now()<end) await delay(80);
                const stored=queue();
                assert.equal(stored.length,1);
                assert.equal(stored[0].session_id,rows[0].session);
                assert.equal(stored[0].text,"hello");
                assert.equal(stored[0].status,"done");
                plugin("disable","palette","--review",active.review);
                assert.notEqual(call("plugins",...command,"--session",rows[0].session).status,0);
                assert.equal(queue().length,1);
            } finally {
                db.close();
            }
            assert.equal(call("engine","stop").status,0);
            assert.equal(await Promise.race([exited,delay(20000).then(()=>-1)]),0);
            console.log("One selected message reached the fake Codex; render, absent selection, other session and revoked installation did not enqueue.");
            return;
        }
        for (const [n,row] of rows.entries()) {
            const shown=plugin(...render("count",active.review,row.session)).panel.root.text;
            const feed=JSON.parse(shown);
            assert.equal(feed.length,1);
            assert.equal(feed[0].role,"assistant");
            assert(feed[0].text.includes(row.text));
            assert(!shown.includes(secret) && !shown.includes(rows[1-n].text) && !shown.includes("private control") && !shown.includes("private tool"));
        }
        assert.equal(plugin(...render("foreign",active.review,rows[0].session)).panel.root.text,"denied");
        assert.equal(plugin(...render("count",active.review)).panel.root.text,"denied");
        for (const row of rows) {
            assert.equal(plugin("run-command","palette","check","--review",active.review,"--session",row.session).kind,"command_finished");
        }
        assert.notEqual(call("plugins","run-command","palette","check","--review",active.review).status,0);
        plugin("disable","palette","--review",active.review);
        assert.notEqual(call("plugins",...render("count",active.review,rows[0].session)).status,0);
        assert.equal(call("engine","stop").status,0);
        assert.equal(await Promise.race([exited,delay(20000).then(()=>-1)]),0);
        console.log("Two selected feeds verified; foreign session, absent context and withdrawn installation refused.");
    } finally {
        if(engine.exitCode===null && engine.signalCode===null) {engine.kill();await exited;}
    }
}
run().catch(error=>{console.error(error.message);process.exitCode=1;});

"""Record `opencode acp` conversations as fixtures that are safe to commit.

Usage: python -X utf8 record.py [scenario ...]
With no arguments every scenario runs. Model turns use OpenCode's free model
(`opencode/deepseek-v4.1-flash-free`), so a run costs nothing and needs no key.

How it runs OpenCode, isolated from the user's own setup:
- the native `opencode.exe` of the global npm package `opencode-ai`;
- an environment built from scratch: only system variables a Windows process
  needs, nothing inherited (no `*_API_KEY`, no tokens);
- `USERPROFILE`, `HOME`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, `TMP` and every
  `XDG_*_HOME` point into one temporary folder, so OpenCode's config, data,
  cache and state live there; `OPENCODE_CONFIG` names a config file of ours
  (permissions `ask`, no MCP servers), `OPENCODE_TEST_MANAGED_CONFIG_DIR` an
  empty folder (no machine-wide config), and `OPENCODE_DISABLE_CLAUDE_CODE`,
  `OPENCODE_DISABLE_EXTERNAL_SKILLS`, `OPENCODE_DISABLE_DEFAULT_PLUGINS`,
  `OPENCODE_DISABLE_AUTOUPDATE`, `OPENCODE_DISABLE_LSP_DOWNLOAD` keep it from
  reading anything of the user's or downloading anything;
- the agent works in a fresh `git init` folder inside the temporary one, so it
  does not look for instruction files above it;
- every process runs without a console window, inside a job object that kills
  it and everything it started when the script lets go of it;
- the MCP scenario starts a fake MCP server over HTTP on 127.0.0.1 that only
  answers when the `Authorization` header carries the test token.

Raw recordings go to `<repo>/.local/acp-fixtures-raw/` (ignored by git), the
sanitized ones next to this script as `<scenario>.jsonl` (what the agent wrote,
one message per line) and `<scenario>.stdin.jsonl` (what the client sent).
Sanitizing replaces the user's home folder with `<HOME>`, the user and machine
names, the test token with `<KEY>`, and refuses to write a file that still
contains the user name.
"""

import base64
import ctypes
import getpass
import json
import os
import queue
import re
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from public_samples import public_lines

REPO = HERE.parents[4]
RAW = REPO / ".local" / "acp-fixtures-raw"
OPENCODE = Path(os.environ["ProgramFiles"]) / "nodejs" / "node_modules" / "opencode-ai" / "bin" / "opencode.exe"
FREE_MODEL = "deepseek-v4.1-flash-free"
MCP_TOKEN = "navak-fixture-token-0123456789"
TURN_TIMEOUT = 180.0

# ---------------------------------------------------------------- job object

kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)


class IO_COUNTERS(ctypes.Structure):
    _fields_ = [(n, ctypes.c_ulonglong) for n in (
        "ReadOperationCount", "WriteOperationCount", "OtherOperationCount",
        "ReadTransferCount", "WriteTransferCount", "OtherTransferCount")]


class JOBOBJECT_BASIC_LIMIT_INFORMATION(ctypes.Structure):
    _fields_ = [
        ("PerProcessUserTimeLimit", ctypes.c_longlong),
        ("PerJobUserTimeLimit", ctypes.c_longlong),
        ("LimitFlags", wintypes.DWORD),
        ("MinimumWorkingSetSize", ctypes.c_size_t),
        ("MaximumWorkingSetSize", ctypes.c_size_t),
        ("ActiveProcessLimit", wintypes.DWORD),
        ("Affinity", ctypes.c_size_t),
        ("PriorityClass", wintypes.DWORD),
        ("SchedulingClass", wintypes.DWORD),
    ]


class JOBOBJECT_EXTENDED_LIMIT_INFORMATION(ctypes.Structure):
    _fields_ = [
        ("BasicLimitInformation", JOBOBJECT_BASIC_LIMIT_INFORMATION),
        ("IoInfo", IO_COUNTERS),
        ("ProcessMemoryLimit", ctypes.c_size_t),
        ("JobMemoryLimit", ctypes.c_size_t),
        ("PeakProcessMemoryUsed", ctypes.c_size_t),
        ("PeakJobMemoryUsed", ctypes.c_size_t),
    ]


kernel32.CreateJobObjectW.restype = wintypes.HANDLE
kernel32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
kernel32.SetInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
kernel32.TerminateJobObject.argtypes = [wintypes.HANDLE, wintypes.UINT]
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]


def new_job():
    job = kernel32.CreateJobObjectW(None, None)
    if not job:
        raise OSError(ctypes.get_last_error(), "CreateJobObjectW")
    info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION()
    info.BasicLimitInformation.LimitFlags = 0x2000  # KILL_ON_JOB_CLOSE
    if not kernel32.SetInformationJobObject(job, 9, ctypes.byref(info), ctypes.sizeof(info)):
        raise OSError(ctypes.get_last_error(), "SetInformationJobObject")
    return job


# ------------------------------------------------------------- environment


def isolated_env(root: Path):
    home = root / "home"
    dirs = {
        "USERPROFILE": home,
        "HOME": home,
        "APPDATA": home / "AppData" / "Roaming",
        "LOCALAPPDATA": home / "AppData" / "Local",
        "TEMP": root / "tmp",
        "TMP": root / "tmp",
        "XDG_CONFIG_HOME": root / "xdg" / "config",
        "XDG_DATA_HOME": root / "xdg" / "data",
        "XDG_CACHE_HOME": root / "xdg" / "cache",
        "XDG_STATE_HOME": root / "xdg" / "state",
        "OPENCODE_TEST_MANAGED_CONFIG_DIR": root / "managed",
    }
    for path in dirs.values():
        path.mkdir(parents=True, exist_ok=True)
    config = root / "opencode.json"
    config.write_text(json.dumps({
        "$schema": "https://opencode.ai/config.json",
        "autoupdate": False,
        "share": "disabled",
        "permission": {"bash": "ask", "edit": "ask", "webfetch": "ask"},
    }), encoding="utf-8")
    system_root = os.environ.get("SystemRoot", r"C:\Windows")
    env = {name: str(path) for name, path in dirs.items()}
    env.update({
        "SystemRoot": system_root,
        "windir": system_root,
        "SystemDrive": os.environ.get("SystemDrive", "C:"),
        "ComSpec": os.environ.get("ComSpec", system_root + r"\system32\cmd.exe"),
        "PATHEXT": ".COM;.EXE;.BAT;.CMD",
        "PATH": ";".join([
            system_root + r"\system32",
            system_root,
            system_root + r"\System32\WindowsPowerShell\v1.0",
            str(Path(os.environ["ProgramFiles"]) / "Git" / "cmd"),
        ]),
        "NUMBER_OF_PROCESSORS": os.environ.get("NUMBER_OF_PROCESSORS", "4"),
        "PROCESSOR_ARCHITECTURE": os.environ.get("PROCESSOR_ARCHITECTURE", "AMD64"),
        "OS": "Windows_NT",
        "OPENCODE_CONFIG": str(config),
        "OPENCODE_DISABLE_AUTOUPDATE": "1",
        "OPENCODE_DISABLE_CLAUDE_CODE": "1",
        "OPENCODE_DISABLE_EXTERNAL_SKILLS": "1",
        "OPENCODE_DISABLE_DEFAULT_PLUGINS": "1",
        "OPENCODE_DISABLE_LSP_DOWNLOAD": "1",
    })
    return env


# ------------------------------------------------------------- the agent


class Agent:
    """One `opencode acp` process and the lines that went each way."""

    def __init__(self, root: Path, cwd: Path, name: str):
        self.name = name
        self.out_lines = []
        self.in_lines = []
        self.lines = queue.Queue()
        self.next_id = 0
        self.job = new_job()
        self.stderr = open(RAW / f"{name}.stderr.txt", "wb")
        self.proc = subprocess.Popen(
            [str(OPENCODE), "acp"],
            cwd=str(cwd),
            env=isolated_env(root),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        if not kernel32.AssignProcessToJobObject(self.job, int(self.proc._handle)):
            self.proc.kill()
            raise OSError(ctypes.get_last_error(), "AssignProcessToJobObject")
        threading.Thread(target=self._read, daemon=True).start()
        self.started = time.monotonic()

    def _read(self):
        for raw in self.proc.stdout:
            line = raw.decode("utf-8", errors="replace").rstrip("\r\n")
            if line:
                self.out_lines.append(line)
                self.lines.put(line)
        self.lines.put(None)

    def send(self, message):
        message = {"jsonrpc": "2.0", **message}
        line = json.dumps(message, ensure_ascii=False)
        self.in_lines.append(line)
        self.proc.stdin.write((line + "\n").encode("utf-8"))
        self.proc.stdin.flush()

    def request(self, method, params, on_message=None, timeout=TURN_TIMEOUT):
        self.next_id += 1
        rid = self.next_id
        self.send({"id": rid, "method": method, "params": params})
        return self.wait_for(rid, on_message, timeout)

    def notify(self, method, params):
        self.send({"method": method, "params": params})

    def wait_for(self, rid, on_message=None, timeout=TURN_TIMEOUT):
        deadline = time.monotonic() + timeout
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"{self.name}: no answer to request {rid}")
            try:
                line = self.lines.get(timeout=left)
            except queue.Empty:
                continue
            if line is None:
                raise RuntimeError(f"{self.name}: the agent exited")
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            if "method" in message and "id" in message:
                self.answer_request(message, on_message)
                continue
            if "method" in message:
                if on_message:
                    on_message(self, message)
                continue
            if message.get("id") == rid:
                if "error" in message:
                    return {"__error__": message["error"]}
                return message.get("result")

    def answer_request(self, message, on_message):
        reply = on_message(self, message) if on_message else None
        if reply is None:
            reply = {"error": {"code": -32601, "message": "method not supported"}}
        self.send({"id": message["id"], **reply})

    def drain(self, seconds):
        """Keeps reading for a while after the last answer, so late
        notifications land in the recording too."""
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            try:
                line = self.lines.get(timeout=max(0.0, deadline - time.monotonic()))
            except queue.Empty:
                break
            if line is None:
                break

    def close(self):
        if self.job is None:
            return
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        kernel32.TerminateJobObject(self.job, 1)
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass
        kernel32.CloseHandle(self.job)
        self.job = None
        self.stderr.close()


def handshake(agent):
    return agent.request("initialize", {
        "protocolVersion": 1,
        "clientCapabilities": {"fs": {"readTextFile": False, "writeTextFile": False}, "terminal": False},
        "clientInfo": {"name": "navak", "title": "Navak", "version": "0.1.0"},
    }, timeout=60)


def free_model(new_session):
    for option in new_session.get("configOptions") or []:
        if option.get("category") != "model" and option.get("id") != "model":
            continue
        values = []
        for item in option.get("options") or []:
            if "options" in item:
                values += [inner["value"] for inner in item["options"]]
            else:
                values.append(item["value"])
        for value in values:
            if value.endswith("/" + FREE_MODEL):
                return option["id"], value
        for value in values:
            if value.endswith("-free"):
                return option["id"], value
    raise RuntimeError("no free model offered")


def new_session(agent, cwd, mcp_servers=()):
    result = agent.request("session/new", {"cwd": str(cwd), "mcpServers": list(mcp_servers)}, timeout=120)
    if "__error__" in result:
        raise RuntimeError(f"session/new failed: {result}")
    config_id, model = free_model(result)
    agent.request("session/set_config_option", {
        "sessionId": result["sessionId"], "configId": config_id, "value": model,
    }, timeout=60)
    return result["sessionId"]


def prompt(agent, session, blocks, on_message=None):
    if isinstance(blocks, str):
        blocks = [{"type": "text", "text": blocks}]
    return agent.request("session/prompt", {"sessionId": session, "prompt": blocks}, on_message)


def permission_answer(kind):
    """Answers a permission request with the option of `kind`."""

    def on_message(agent, message):
        if message.get("method") != "session/request_permission":
            return None
        options = message["params"]["options"]
        chosen = next((o for o in options if o["kind"] == kind), None)
        if chosen is None:
            print(f"  options offered: {[o['kind'] for o in options]}; no {kind}")
            chosen = options[-1]
        return {"result": {"outcome": {"outcome": "selected", "optionId": chosen["optionId"]}}}

    return on_message


def allow_everything(agent, message):
    if message.get("method") == "session/request_permission":
        option = next(o for o in message["params"]["options"] if o["kind"].startswith("allow"))
        return {"result": {"outcome": {"outcome": "selected", "optionId": option["optionId"]}}}
    return None


COMMAND_PROMPT = (
    "Run the shell command `echo navak-acp` exactly once with your shell tool, "
    "then reply with its output and nothing else."
)


# ------------------------------------------------------------- scenarios


def scenario_text(ctx):
    agent = ctx.agent("text")
    handshake(agent)
    session = new_session(agent, ctx.cwd)
    prompt(agent, session, "Reply with exactly the words: hello from acp")
    agent.drain(2)
    return agent


def permission_scenario(kind):
    def run(ctx):
        agent = ctx.agent(f"perm_{kind}")
        handshake(agent)
        session = new_session(agent, ctx.cwd)
        prompt(agent, session, COMMAND_PROMPT, permission_answer(kind))
        if kind == "allow_always":
            # The same command again: an `allow_always` should not ask twice.
            prompt(agent, session, "Run `echo navak-acp` once more and reply with its output.",
                   permission_answer("reject_once"))
        agent.drain(2)
        return agent

    return run


def scenario_perm_cancelled(ctx):
    agent = ctx.agent("perm_cancelled")
    handshake(agent)
    session = new_session(agent, ctx.cwd)

    def on_message(agent, message):
        if message.get("method") == "session/request_permission":
            agent.notify("session/cancel", {"sessionId": session})
            return {"result": {"outcome": {"outcome": "cancelled"}}}
        return None

    prompt(agent, session, COMMAND_PROMPT, on_message)
    agent.drain(3)
    return agent


def scenario_cancel(ctx):
    agent = ctx.agent("cancel")
    handshake(agent)
    session = new_session(agent, ctx.cwd)
    sent = []

    def on_message(agent, message):
        update = (message.get("params") or {}).get("update") or {}
        if message.get("method") == "session/update" and not sent and update.get("sessionUpdate") in (
            "agent_message_chunk", "agent_thought_chunk"
        ):
            sent.append(True)
            agent.notify("session/cancel", {"sessionId": session})
        return None

    prompt(agent, session, "Write the numbers from 1 to 400 in words, one per line.", on_message)
    agent.drain(3)
    return agent


def scenario_load(ctx):
    first = ctx.agent("load_first")
    handshake(first)
    session = new_session(first, ctx.cwd)
    prompt(first, session, "Remember the word kiwi. Reply with just: OK")
    first.drain(1)
    first.close()
    ctx.done(first)

    second = ctx.agent("load")
    init = handshake(second)
    caps = init.get("agentCapabilities") or {}
    if (caps.get("sessionCapabilities") or {}).get("list") is not None:
        second.request("session/list", {"cwd": str(ctx.cwd)}, timeout=60)
    if caps.get("loadSession"):
        second.request("session/load", {"sessionId": session, "cwd": str(ctx.cwd), "mcpServers": []}, timeout=120)
        prompt(second, session, "Which word did I ask you to remember? Reply with the word only.")
    second.drain(2)
    second.close()
    ctx.done(second)

    third = ctx.agent("resume")
    init = handshake(third)
    caps = init.get("agentCapabilities") or {}
    if (caps.get("sessionCapabilities") or {}).get("resume") is not None:
        third.request("session/resume", {"sessionId": session, "cwd": str(ctx.cwd), "mcpServers": []},
                      timeout=120)
        prompt(third, session, "Repeat that word once more, word only.")
    else:
        print("  session/resume not offered")
    # An unknown session: what the agent answers.
    third.request("session/load", {"sessionId": "ses_0000000000000000000000000", "cwd": str(ctx.cwd),
                                   "mcpServers": []}, timeout=60)
    third.drain(2)
    return third


def png(width, height, rgb):
    raw = b"".join(b"\x00" + bytes(rgb) * width for _ in range(height))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def scenario_image(ctx):
    agent = ctx.agent("image")
    handshake(agent)
    session = new_session(agent, ctx.cwd)
    data = base64.b64encode(png(16, 16, (220, 20, 20))).decode("ascii")
    prompt(agent, session, [
        {"type": "text", "text": "What colour is this picture? Reply with one word."},
        {"type": "image", "mimeType": "image/png", "data": data},
    ])
    agent.drain(2)
    return agent


def scenario_config(ctx):
    agent = ctx.agent("config")
    handshake(agent)
    result = agent.request("session/new", {"cwd": str(ctx.cwd), "mcpServers": []}, timeout=120)
    session = result["sessionId"]
    config_id, model = free_model(result)
    agent.request("session/set_config_option", {"sessionId": session, "configId": config_id, "value": model})
    for option in result.get("configOptions") or []:
        if option.get("category") == "mode" or option.get("id") == "mode":
            values = [o["value"] for o in option.get("options") or [] if "value" in o]
            other = next((v for v in values if v != option.get("currentValue")), None)
            if other:
                agent.request("session/set_config_option",
                              {"sessionId": session, "configId": option["id"], "value": other})
            break
    if result.get("modes"):
        modes = result["modes"]
        agent.request("session/set_mode", {"sessionId": session, "modeId": modes["currentModeId"]})
    # A value that is not on the list.
    agent.request("session/set_config_option", {"sessionId": session, "configId": config_id,
                                                "value": "nosuch/model"})
    agent.drain(2)
    return agent


class McpHandler(BaseHTTPRequestHandler):
    log = []

    def log_message(self, *args):
        pass

    def do_GET(self):
        McpHandler.log.append({"verb": "GET", "auth_ok": self._auth_ok()})
        self.send_response(405)
        self.end_headers()

    def do_DELETE(self):
        self.send_response(200)
        self.end_headers()

    def _auth_ok(self):
        return self.headers.get("Authorization") == f"Bearer {MCP_TOKEN}"

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        auth_ok = self._auth_ok()
        try:
            message = json.loads(body)
        except json.JSONDecodeError:
            message = {}
        McpHandler.log.append({"verb": "POST", "method": message.get("method"), "auth_ok": auth_ok})
        if not auth_ok:
            self.send_response(401)
            self.end_headers()
            return
        if "id" not in message:
            self.send_response(202)
            self.end_headers()
            return
        method = message.get("method")
        if method == "initialize":
            result = {"protocolVersion": message["params"].get("protocolVersion", "2025-06-18"),
                      "capabilities": {"tools": {}}, "serverInfo": {"name": "navak-fixture", "version": "1"}}
        elif method == "tools/list":
            result = {"tools": [{"name": "ping", "description": "Answers pong.",
                                 "inputSchema": {"type": "object", "properties": {}}}]}
        elif method == "tools/call":
            result = {"content": [{"type": "text", "text": "pong-7731"}], "isError": False}
        else:
            result = {}
        data = json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def scenario_mcp(ctx):
    server = ThreadingHTTPServer(("127.0.0.1", 0), McpHandler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_address[1]}/mcp"
    try:
        agent = ctx.agent("mcp")
        handshake(agent)
        session = new_session(agent, ctx.cwd, [{
            "type": "http", "name": "navak", "url": url,
            "headers": [{"name": "Authorization", "value": f"Bearer {MCP_TOKEN}"}],
        }])
        prompt(agent, session, "Call the ping tool of the navak MCP server once and reply with what it returned.",
               allow_everything)
        agent.drain(2)
    finally:
        server.shutdown()
    (RAW / "mcp.server.json").write_text(json.dumps(McpHandler.log, indent=1), encoding="utf-8")
    print(f"  MCP server saw: {McpHandler.log}")
    return agent


SCENARIOS = {
    "text": scenario_text,
    "perm_allow_once": permission_scenario("allow_once"),
    "perm_allow_always": permission_scenario("allow_always"),
    "perm_reject_once": permission_scenario("reject_once"),
    "perm_reject_always": permission_scenario("reject_always"),
    "perm_cancelled": scenario_perm_cancelled,
    "cancel": scenario_cancel,
    "load": scenario_load,
    "image": scenario_image,
    "config": scenario_config,
    "mcp": scenario_mcp,
}

# ------------------------------------------------------------- sanitizing


def sanitizer():
    user = getpass.getuser()
    host = socket.gethostname()
    profile = os.environ.get("USERPROFILE", "")
    rules = []
    for form in {profile, profile.replace("\\", "/")}:
        if form:
            rules.append((re.compile(re.escape(form), re.I), "<HOME>"))
            rules.append((re.compile(re.escape(form.replace("\\", "\\\\")), re.I), "<HOME>"))
    rules.append((re.compile(re.escape(MCP_TOKEN)), "<KEY>"))
    rules.append((re.compile(r"\b" + re.escape(user) + r"\b", re.I), "user"))
    rules.append((re.compile(r"\b" + re.escape(host) + r"\b", re.I), "host"))

    def clean(text):
        for pattern, value in rules:
            text = pattern.sub(value, text)
        if re.search(re.escape(user), text, re.I):
            raise RuntimeError("user name left after sanitizing")
        return text

    return clean


class Context:
    def __init__(self, root: Path):
        self.root = root
        self.cwd = root / "ws"
        self.cwd.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "init", "-q", str(self.cwd)], check=True, creationflags=subprocess.CREATE_NO_WINDOW)
        (self.cwd / "README.md").write_text("fixture workspace\n", encoding="utf-8")
        self.agents = []

    def agent(self, name):
        agent = Agent(self.root, self.cwd, name)
        self.agents.append(agent)
        return agent

    def done(self, agent):
        save(agent)


def save(agent):
    clean = sanitizer()
    (RAW / f"{agent.name}.jsonl").write_text("\n".join(agent.out_lines) + "\n", encoding="utf-8")
    (RAW / f"{agent.name}.stdin.jsonl").write_text("\n".join(agent.in_lines) + "\n", encoding="utf-8")
    (HERE / f"{agent.name}.jsonl").write_text(public_lines("acp", clean("\n".join(agent.out_lines))) + "\n", encoding="utf-8")
    (HERE / f"{agent.name}.stdin.jsonl").write_text(public_lines("acp", clean("\n".join(agent.in_lines))) + "\n", encoding="utf-8")
    print(f"  {agent.name}: {len(agent.out_lines)} lines in, {len(agent.in_lines)} out, "
          f"{time.monotonic() - agent.started:.1f}s")


def main():
    RAW.mkdir(parents=True, exist_ok=True)
    names = sys.argv[1:] or list(SCENARIOS)
    version = subprocess.run([str(OPENCODE), "--version"], capture_output=True, text=True,
                             creationflags=subprocess.CREATE_NO_WINDOW,
                             env=isolated_env(Path(tempfile.mkdtemp(prefix="navak-acp-v-")))).stdout.strip()
    print(f"opencode {version}")
    for name in names:
        print(f"{name}:")
        root = Path(tempfile.mkdtemp(prefix="navak-acp-"))
        ctx = Context(root)
        try:
            agent = SCENARIOS[name](ctx)
            agent.close()
            save(agent)
        except Exception as err:  # keep going: one scenario must not stop the rest
            print(f"  failed: {err!r}")
            for agent in ctx.agents:
                agent.close()
                save(agent)


if __name__ == "__main__":
    main()

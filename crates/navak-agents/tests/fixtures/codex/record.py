"""Record `codex app-server` conversations as fixtures that are safe to commit.

Usage: python -X utf8 record.py [scenario ...]
With no arguments every scenario runs. Each scenario is one short process with
one or two model turns, so a full run costs about ten turns of the
subscription; run only the scenarios you need.

How it runs Codex:
- the direct `codex.exe` from the npm package, not the `codex.js` wrapper;
- the signed-in user's own Codex home (the login lives there), but every
  thread is `ephemeral` (no rollout file) and `CODEX_SQLITE_HOME` points into
  the temporary folder; only `history` saves a thread, because resuming
  needs one, and deletes it through Codex (`thread/delete`) at the end;
- the user's MCP servers are switched off by name and apps and plugins are
  disabled with `-c`/`--disable`, so no MCP server starts;
- the agent works in a fresh temporary folder, never in the repository;
- `mcp_status` runs no model turn and uses a Codex home of its own (a
  temporary folder with made-up MCP servers, no login): the user's servers
  and their names never appear in it.

Raw recordings go to `<repo>/.local/codex-fixtures-raw/` (ignored by git), the
sanitized ones next to this script as `<scenario>.jsonl` (what the server
wrote, one message per line) and `<scenario>.stdin.jsonl` (what the client
sent). Sanitizing replaces the Windows user name and the machine name, drops
installation and account identifiers and e-mails, and refuses to write a file
that still contains the user name or an e-mail.
"""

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
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from public_samples import public_lines

REPO = HERE.parents[4]
RAW = REPO / ".local" / "codex-fixtures-raw"
PACKAGE = Path(os.environ["ProgramFiles"]) / "nodejs" / "node_modules" / "@openai" / "codex"
MODEL = "gpt-6-luna"
EFFORT = "low"

def user_mcp_servers():
    """Names of the MCP servers in the user's Codex config and whether each is
    reached by `url`. Only section headers and key names are looked at, never
    values."""
    home = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")
    servers, current = {}, None
    try:
        lines = (home / "config.toml").read_text(encoding="utf-8").splitlines()
    except OSError:
        return servers
    for line in lines:
        header = re.match(r"^\s*\[mcp_servers\.([A-Za-z0-9_-]+)\]\s*$", line)
        if header:
            current = header.group(1)
            servers[current] = False
        elif line.lstrip().startswith("["):
            current = None
        elif current and re.match(r"^\s*url\s*=", line):
            servers[current] = True
    return servers


def isolation_flags():
    """Switches off apps, plugins and every MCP server of the user. A server
    keeps its transport kind (`url` or `command`): overriding only `enabled`
    fails to start."""
    flags = ["-c", "plugins={}", "--disable", "apps", "--disable", "plugins"]
    for name, is_url in user_mcp_servers().items():
        target = 'url="http://127.0.0.1:1/mcp"' if is_url else 'command="cmd.exe"'
        flags += ["-c", f"mcp_servers.{name}={{{target}, enabled=false}}"]
    return flags


def codex_exe():
    return next(PACKAGE.rglob("bin/codex.exe"))


USER = getpass.getuser()
HOST = socket.gethostname()
EMAIL = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}")
DROP_KEYS = re.compile(
    r"^(installationId|email|accountId|account_id|userId|user_id|organizationId|"
    r"workspaceId|chatgptAccountId|authToken|accessToken|refreshToken|idToken)$"
)


def scrub(value):
    if isinstance(value, dict):
        out = {}
        for key, val in value.items():
            if DROP_KEYS.match(key) and val is not None:
                out[key] = "redacted"
            elif key == "serverName" and isinstance(val, str):
                out[key] = "host"
            else:
                out[key] = scrub(val)
        return out
    if isinstance(value, list):
        return [scrub(val) for val in value]
    if isinstance(value, str):
        text = value.replace(f"\\Users\\{USER}", "\\Users\\user").replace(f"/Users/{USER}", "/Users/user")
        text = text.replace(HOST, "host")
        return EMAIL.sub("redacted", text)
    return value


def check_clean(text, path):
    if USER.lower() in text.lower() or EMAIL.search(text):
        raise SystemExit(f"{path} still holds the user name or an e-mail; not written")


class Session:
    """One `codex app-server` process; records both directions."""

    def __init__(self, name, cwd, codex_home=None, flags=None, extra_env=None):
        self.name = name
        RAW.mkdir(parents=True, exist_ok=True)
        self.out_lines = []
        self.in_lines = []
        env = os.environ.copy()
        sqlite = Path(cwd).parent / "sqlite"
        sqlite.mkdir(parents=True, exist_ok=True)
        env["CODEX_SQLITE_HOME"] = str(sqlite)
        if codex_home is not None:
            env["CODEX_HOME"] = str(codex_home)
        env.update(extra_env or {})
        self.p = subprocess.Popen(
            [str(codex_exe()), "app-server", *(isolation_flags() if flags is None else flags)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            cwd=cwd, env=env, creationflags=subprocess.CREATE_NO_WINDOW,
        )
        self.q = queue.Queue()
        self.id = 0
        self.decisions = []
        self.approvals = 0
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for raw in self.p.stdout:
            line = raw.decode("utf-8", "replace").rstrip("\r\n")
            self.out_lines.append(line)
            try:
                self.q.put(json.loads(line))
            except ValueError:
                pass
        self.q.put(None)

    def send(self, msg):
        line = json.dumps(msg, ensure_ascii=False)
        self.in_lines.append(line)
        self.p.stdin.write((line + "\n").encode("utf-8"))
        self.p.stdin.flush()

    def answer_server_request(self, msg):
        method = msg["method"]
        if method in ("item/commandExecution/requestApproval", "item/fileChange/requestApproval"):
            decision = self.decisions[min(self.approvals, len(self.decisions) - 1)] if self.decisions else "decline"
            self.approvals += 1
            self.send({"id": msg["id"], "result": {"decision": decision}})
        else:
            self.send({"id": msg["id"], "error": {"code": -32601, "message": "not supported by this client"}})

    def wait(self, pred, timeout=180):
        end = time.monotonic() + timeout
        while True:
            left = end - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"{self.name}: no matching message")
            msg = self.q.get(timeout=left)
            if msg is None:
                raise EOFError(f"{self.name}: stdout closed")
            if "method" in msg and "id" in msg:
                self.answer_server_request(msg)
            if pred(msg):
                return msg

    def request(self, method, params=None, timeout=60):
        self.id += 1
        rid = self.id
        msg = {"method": method, "id": rid}
        if params is not None:
            msg["params"] = params
        self.send(msg)
        return self.wait(lambda m: m.get("id") == rid and "method" not in m, timeout)

    def initialize(self):
        reply = self.request("initialize", {
            "clientInfo": {"name": "navak_fixture", "version": "0.1.0"},
            "capabilities": {"experimentalApi": True},
        })
        self.send({"method": "initialized"})
        return reply

    def start_thread(self, cwd):
        reply = self.request("thread/start", {
            "cwd": cwd, "model": MODEL, "sandbox": "read-only",
            "approvalPolicy": "on-request", "approvalsReviewer": "user", "ephemeral": True,
        })
        return reply["result"]["thread"]["id"]

    def start_turn(self, thread_id, inputs):
        reply = self.request("turn/start", {"threadId": thread_id, "input": inputs, "effort": EFFORT})
        return reply.get("result", {}).get("turn", {}).get("id")

    def turn_completed(self, timeout=240):
        return self.wait(lambda m: m.get("method") == "turn/completed", timeout)

    def close(self):
        self.p.stdin.close()
        try:
            self.p.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.p.kill()
            self.p.wait(timeout=10)
        time.sleep(0.3)
        self.save()

    def save(self):
        (RAW / f"{self.name}.jsonl").write_text("\n".join(self.out_lines) + "\n", encoding="utf-8")
        (RAW / f"{self.name}.stdin.jsonl").write_text("\n".join(self.in_lines) + "\n", encoding="utf-8")
        for suffix, lines in ((".jsonl", self.out_lines), (".stdin.jsonl", self.in_lines)):
            clean = []
            for line in lines:
                try:
                    clean.append(json.dumps(scrub(json.loads(line)), ensure_ascii=False, separators=(",", ":")))
                except ValueError:
                    continue
            text = public_lines("codex", "\n".join(clean)) + "\n"
            path = HERE / f"{self.name}{suffix}"
            check_clean(text, path)
            path.write_text(text, encoding="utf-8", newline="\n")


def text(prompt):
    return [{"type": "text", "text": prompt, "text_elements": []}]


WRITE_PROMPT = (
    "Run this exact PowerShell command with your shell tool: "
    "Set-Content -Path probe.txt -Value navak-probe . The sandbox is read-only, so ask for "
    "escalated permissions for this command on the first try. Then reply with one word: done."
)


def approval(name, decisions, prompt=WRITE_PROMPT):
    def run(s, cwd):
        s.decisions = decisions
        thread = s.start_thread(cwd)
        s.start_turn(thread, text(prompt))
        s.turn_completed()
    return run


def interrupt(s, cwd):
    thread = s.start_thread(cwd)
    turn = s.start_turn(thread, text("Count from 1 to 400 in words, one number per line. Use no tools."))
    s.wait(lambda m: m.get("method") == "item/agentMessage/delta")
    s.request("turn/interrupt", {"threadId": thread, "turnId": turn})
    s.turn_completed()


def steer(s, cwd):
    thread = s.start_thread(cwd)
    turn = s.start_turn(thread, text("Count from 1 to 300 in words, one number per line. Use no tools."))
    s.wait(lambda m: m.get("method") == "item/agentMessage/delta")
    s.request("turn/steer", {"threadId": thread, "expectedTurnId": turn,
                             "input": text("Stop counting now and reply with the single word: steered")})
    s.turn_completed()


def png_3x2(path):
    rows = b"".join(b"\x00" + b"\xff\x00\x00" * 3 for _ in range(2))
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    data = (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 3, 2, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
    Path(path).write_bytes(data)


def image(s, cwd):
    picture = os.path.join(cwd, "red.png")
    png_3x2(picture)
    thread = s.start_thread(cwd)
    s.start_turn(thread, text("What colour is this picture? Reply with one word. Use no tools.")
                 + [{"type": "localImage", "path": picture}])
    s.turn_completed()


def fork(s, cwd):
    thread = s.start_thread(cwd)
    s.start_turn(thread, text("Reply with the single word: pong. Use no tools."))
    s.turn_completed()
    reply = s.request("thread/fork", {"threadId": thread, "ephemeral": True, "excludeTurns": True})
    forked = reply.get("result", {}).get("thread", {}).get("id")
    if forked:
        s.start_turn(forked, text("Which single word did you reply with before? Reply with it only."))
        s.turn_completed()


def turn_error(s, cwd):
    thread = s.start_thread(cwd)
    reply = s.request("turn/start", {"threadId": thread, "input": text("Reply with: pong"),
                                     "model": "navak-no-such-model"})
    if "result" in reply:
        s.turn_completed()


def resume_unknown(s, cwd):
    s.request("thread/resume", {"threadId": "01a20000-0000-7000-8000-000000000000", "excludeTurns": True})


def models(s, cwd):
    """No turn: the sandbox check and the model list."""
    s.request("windowsSandbox/readiness", {})
    s.request("model/list", {})


def history(s, cwd):
    """A saved thread (not ephemeral: resuming needs its rollout under the
    user's Codex home), its history, then a second process that resumes it,
    reads it and deletes it through Codex. One model turn."""
    thread = s.request("thread/start", {
        "cwd": cwd, "model": MODEL, "sandbox": "read-only",
        "approvalPolicy": "on-request", "approvalsReviewer": "user", "ephemeral": False,
    })["result"]["thread"]["id"]
    s.start_turn(thread, text("Reply with the single word: pong. Use no tools."))
    s.turn_completed()
    s.request("thread/items/list", {"threadId": thread, "limit": 10, "sortDirection": "desc"})
    # Only threads of this temporary folder: never the user's other threads.
    s.request("thread/list", {"cwd": cwd, "limit": 5, "sortKey": "updated_at"})
    s.p.stdin.close()
    s.p.wait(timeout=20)
    again = Session("history_resume", cwd)
    try:
        again.initialize()
        again.request("thread/resume", {
            "threadId": thread, "cwd": cwd, "sandbox": "read-only",
            "approvalPolicy": "on-request", "approvalsReviewer": "user", "excludeTurns": True,
        })
        again.request("thread/items/list", {"threadId": thread, "limit": 1, "sortDirection": "desc"})
        again.request("thread/delete", {"threadId": thread})
    finally:
        again.close()


MCP_FIXTURE_CONFIG = """[mcp_servers.user_docs]
url = "http://127.0.0.1:1/user-docs/mcp"

[mcp_servers.user_tool]
command = "cmd.exe"
args = ["/c", "exit"]
"""


def mcp_session(name, cwd):
    """A process with a Codex home of its own holding two made-up servers of
    "the user", and one server given the way Navak gives its gateway's
    servers: `-c` with `bearer_token_env_var`, the token in the environment."""
    home = Path(cwd).parent / "codex-home"
    home.mkdir()
    (home / "config.toml").write_text(MCP_FIXTURE_CONFIG, encoding="utf-8")
    flags = ["-c", "plugins={}", "--disable", "apps", "--disable", "plugins",
             "-c", 'mcp_servers.navak_docs={url="http://127.0.0.1:1/docs/mcp", '
                   'bearer_token_env_var="NAVAK_MCP_TOKEN"}']
    return Session(name, cwd, codex_home=home, flags=flags,
                   extra_env={"NAVAK_MCP_TOKEN": "fixture-token"})


def mcp_status(s, cwd):
    """No turn: a thread and the list of its MCP servers."""
    thread = s.start_thread(cwd)
    s.request("mcpServerStatus/list", {"threadId": thread, "detail": "toolsAndAuthOnly"}, timeout=90)


SESSIONS = {"mcp_status": mcp_session}

SCENARIOS = {
    "models": models,
    "history": history,
    "cmd_accept": approval("cmd_accept", ["accept"]),
    "cmd_decline": approval("cmd_decline", ["decline"]),
    "cmd_cancel": approval("cmd_cancel", ["cancel"]),
    "edit_accept": approval("edit_accept", ["accept"], (
        "Create the file notes.txt containing the line navak-edit by applying a patch with your "
        "file editing tool (not a shell command). Then reply with one word: done.")),
    "interrupt": interrupt,
    "steer": steer,
    "image": image,
    "fork": fork,
    "turn_error": turn_error,
    "resume_unknown": resume_unknown,
    "mcp_status": mcp_status,
}


def main():
    names = sys.argv[1:] or list(SCENARIOS)
    for name in names:
        work = Path(tempfile.mkdtemp(prefix="navak-codex-"))
        cwd = work / "ws"
        cwd.mkdir()
        s = SESSIONS.get(name, Session)(name, str(cwd))
        try:
            s.initialize()
            SCENARIOS[name](s, str(cwd))
        except Exception as err:  # keep what was recorded so far
            print(f"{name}: {err}", file=sys.stderr)
        finally:
            s.close()
        files = sorted(p.name for p in cwd.iterdir())
        print(f"{name}: {len(s.out_lines)} lines, workspace {files}")


if __name__ == "__main__":
    main()

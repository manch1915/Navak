"""Writes `session.jsonl`: a synthetic Claude Code transcript for the feed tests.

Every value is made up; the shapes follow transcripts written by CLI 2.1.302
(record kinds, field names, one record per content block, `usage` on each
assistant record, pictures as base64 blocks). Nothing comes from a real
session, so there is nothing to scrub.

Usage: python -X utf8 make_session.py
"""

import json
import os

PNG_3X2 = "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII="
SESSION = "0b8f3c1e-2a4d-4e5f-8a6b-7c8d9e0f1a2b"
BASE = {
    "isSidechain": False,
    "userType": "external",
    "entrypoint": "cli",
    "cwd": "C:\\Users\\user\\work\\demo",
    "sessionId": SESSION,
    "version": "2.1.302",
    "gitBranch": "main",
}


def rec(n, ts, **fields):
    record = dict(parentUuid=None, **BASE)
    record.update(fields)
    record["uuid"] = f"10000000-0000-4000-8000-{n:012d}"
    record["timestamp"] = ts
    return record


def usage(fresh, out, cached, written):
    return {
        "input_tokens": fresh,
        "cache_creation_input_tokens": written,
        "cache_read_input_tokens": cached,
        "output_tokens": out,
        "service_tier": "standard",
    }


def assistant(n, ts, request, message, block, stop, tokens):
    return rec(
        n,
        ts,
        type="assistant",
        requestId=request,
        message={
            "model": "claude-test",
            "id": message,
            "type": "message",
            "role": "assistant",
            "content": [block],
            "stop_reason": stop,
            "usage": tokens,
        },
    )


LONG_OUTPUT = (
    "error[E0425]: cannot find value `x`\n"
    + "  | line of compiler output\n" * 1200
    + "error: aborting due to 1 previous error"
)

LINES = [
    {"type": "permission-mode", "permissionMode": "default", "sessionId": SESSION},
    rec(1, "2026-01-02T03:04:00.000Z", type="attachment", attachment={"type": "hook_success"}),
    rec(2, "2026-01-02T03:04:01.000Z", type="user", isMeta=True,
        message={"role": "user", "content": "<local-command-caveat>injected</local-command-caveat>"}),
    rec(3, "2026-01-02T03:04:02.000Z", type="user", promptId="p1", imagePasteIds=[1],
        message={"role": "user", "content": [
            {"type": "text", "text": "Why does the build fail? Screenshot attached."},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG_3X2}},
        ]}),
    assistant(4, "2026-01-02T03:04:05.000Z", "req_1", "msg_1",
              {"type": "thinking", "thinking": "Check the compiler output.", "signature": "sig"},
              None, usage(3, 40, 0, 9000)),
    assistant(5, "2026-01-02T03:04:05.500Z", "req_1", "msg_1",
              {"type": "tool_use", "id": "toolu_01build", "name": "Bash", "input": {"command": "cargo build"}},
              "tool_use", usage(3, 40, 0, 9000)),
    rec(6, "2026-01-02T03:04:09.000Z", type="user", promptId="p1",
        message={"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_01build", "is_error": True, "content": LONG_OUTPUT},
        ]}, toolUseResult={"stdout": "..."}),
    assistant(7, "2026-01-02T03:04:10.000Z", "req_2", "msg_2",
              {"type": "tool_use", "id": "toolu_02shot", "name": "Screenshot", "input": {}},
              "tool_use", usage(2, 12, 9000, 300)),
    rec(8, "2026-01-02T03:04:11.000Z", type="user", promptId="p1",
        message={"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_02shot", "content": [
                {"type": "text", "text": "captured"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG_3X2}},
            ]},
        ]}),
    assistant(9, "2026-01-02T03:04:14.000Z", "req_3", "msg_3",
              {"type": "text", "text": "The variable `x` is not declared. Declare it before use."},
              "end_turn", usage(2, 25, 9300, 120)),
    rec(10, "2026-01-02T03:04:14.100Z", type="system", subtype="stop_hook_summary",
        hookCount=0, hookInfos=[], level="suggestion"),
    rec(11, "2026-01-02T03:04:14.200Z", type="system", subtype="turn_duration",
        durationMs=12200, messageCount=8),
    {"type": "ai-title", "aiTitle": "Build failure", "sessionId": SESSION},
    {"type": "last-prompt", "lastPrompt": "Why does the build fail?", "sessionId": SESSION},
    rec(12, "2026-01-02T03:05:00.000Z", type="system", subtype="compact_boundary",
        content="Conversation compacted", compactMetadata={"trigger": "manual", "preTokens": 9400}),
    rec(13, "2026-01-02T03:05:00.100Z", type="user", isCompactSummary=True,
        message={"role": "user", "content": "This session is being continued from a previous conversation."}),
    rec(14, "2026-01-02T03:05:30.000Z", type="user", promptId="p2",
        message={"role": "user", "content": "Thanks, it builds now."}),
]

if __name__ == "__main__":
    out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "session.jsonl")
    with open(out, "w", encoding="utf8", newline="\n") as f:
        for line in LINES:
            f.write(json.dumps(line, separators=(",", ":"), ensure_ascii=False) + "\n")

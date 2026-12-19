"""Turn raw `claude` stream-json recordings into fixtures that are safe to commit.

Usage: python -X utf8 sanitize.py [raw_dir] [out_dir]
Defaults: raw_dir = ./raw next to this script, out_dir = this script's directory.

What it does to every line:
- replaces the Windows user name inside paths with `user`;
- blanks machine-specific values (messaging socket, memory paths);
- drops account identifiers (e-mail, organisation and account ids) wherever they appear;
- replaces any e-mail-like string with `redacted`;
- trims long catalogue arrays in `system/init` to a couple of entries.
Streamed deltas (`partial_json`, `text`, `thinking`) are also joined per content
block and scrubbed whole, since a stream may cut a path anywhere, even inside
the user name; the pieces keep their count and their cut points.
Shared aliases preserve resume/fork relations. Catalogs and account limits use public test data.
The script refuses to write a file that still contains the user name or an e-mail.
"""

import getpass
import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from public_samples import public_lines

RAW = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "raw")
OUT = sys.argv[2] if len(sys.argv) > 2 else HERE

EMAIL = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}")
# Keys that identify an account or organisation; removed at any depth.
DROP_KEYS = {
    "email", "userEmail", "user_email", "orgId", "orgName", "organizationId",
    "organization_uuid", "organizationUuid", "account_uuid", "accountUuid", "accountId",
}
# Values that only make sense on the recording machine.
BLANK_KEYS = {"messaging_socket_path": "", "memory_paths": {}}
# Catalogue arrays in `system/init` that grow with installed plugins and skills.
TRIM_KEYS = {"slash_commands", "skills", "agents", "plugins", "terminal_slash_commands"}
TRIM_TO = 2


def user_name():
    try:
        return getpass.getuser()
    except Exception:
        return os.environ.get("USERNAME", "")


NAME = user_name()


def scrub_string(s):
    if NAME:
        # Paths appear both as C:\Users\<name>\... and as project slugs C--Users-<name>-...
        s = re.sub(r"(?i)(Users[\\/]+)" + re.escape(NAME) + r"(?=[\\/\"]|$)", r"\1user", s)
        s = re.sub(r"(?i)(Users-)" + re.escape(NAME) + r"(?=-|$)", r"\1user", s)
        # Streamed tool input arrives in pieces, so a path may be cut before `Users`.
        s = re.sub(r"(?i)(?<=[\\/])" + re.escape(NAME) + r"(?=[\\/])", "user", s)
    return EMAIL.sub("redacted", s)


def scrub(value, in_init=False):
    if isinstance(value, dict):
        out = {}
        for k, v in value.items():
            if k in DROP_KEYS:
                continue
            if k in BLANK_KEYS:
                out[k] = BLANK_KEYS[k]
            elif in_init and k in TRIM_KEYS and isinstance(v, list):
                out[k] = [scrub(x) for x in v[:TRIM_TO]]
            else:
                out[k] = scrub(v)
        return out
    if isinstance(value, list):
        return [scrub(x) for x in value]
    if isinstance(value, str):
        return scrub_string(value)
    return value


# Delta kinds and the field holding their piece of text.
DELTA_FIELDS = {"input_json_delta": "partial_json", "text_delta": "text", "thinking_delta": "thinking"}


def name_spans(text):
    """Where the user name stands as a path part in `text`."""
    if not NAME:
        return []
    n = re.escape(NAME)
    pattern = re.compile(r"(?i)(?<=[\\/])" + n + r"(?=[\\/\"]|$)|(?<=Users-)" + n + r"(?=-|$)")
    return [(m.start(), m.end()) for m in pattern.finditer(text)]


def scrub_pieces(pieces):
    """Replaces the user name in the joined pieces, keeping their count and cut points."""
    joined = "".join(pieces)
    spans = name_spans(joined)
    if not spans:
        return list(pieces)
    out, shifts, last = [], [], 0
    for start, end in spans:
        out.append(joined[last:start])
        out.append("user")
        shifts.append((start, end, len("".join(out))))
        last = end
    out.append(joined[last:])
    new = "".join(out)

    def moved(at):
        shift = 0
        for start, end, new_end in shifts:
            if at <= start:
                break
            if at < end:
                # A cut inside the name moves to its end.
                return new_end
            shift = new_end - end
        return at + shift

    cuts, at = [0], 0
    for piece in pieces:
        at += len(piece)
        cuts.append(moved(at))
    return [new[a:b] for a, b in zip(cuts, cuts[1:])]


def delta_streams(objs):
    """The deltas of each streamed content block, with the field holding their text."""
    streams, message = {}, 0
    for obj in objs:
        if not isinstance(obj, dict) or obj.get("type") != "stream_event":
            continue
        event = obj.get("event") or {}
        if event.get("type") == "message_start":
            message += 1
        if event.get("type") != "content_block_delta":
            continue
        delta = event.get("delta") or {}
        field = DELTA_FIELDS.get(delta.get("type"))
        if field is None or not isinstance(delta.get(field), str):
            continue
        key = (obj.get("session_id"), obj.get("parent_tool_use_id"), message, event.get("index"), field)
        streams.setdefault(key, []).append(delta)
    return [(deltas, key[-1]) for key, deltas in streams.items()]


def scrub_streams(objs):
    for deltas, field in delta_streams(objs):
        for delta, piece in zip(deltas, scrub_pieces([d[field] for d in deltas])):
            delta[field] = piece


def joined_texts(objs):
    return ["".join(d[field] for d in deltas) for deltas, field in delta_streams(objs)]


def sanitize_lines(lines):
    objs = []
    for line in lines:
        if not line.strip():
            continue
        obj = json.loads(line)
        is_init = isinstance(obj, dict) and obj.get("type") == "system" and obj.get("subtype") == "init"
        objs.append(scrub(obj, in_init=is_init))
    scrub_streams(objs)
    return objs


def dump(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))


def self_check():
    """A path whose user name is cut across three deltas comes out replaced."""
    if not NAME:
        return
    path = "C:\\\\Users\\\\" + NAME + "\\\\Projects"
    cut = path.index(NAME) + 2
    pieces = ['{"file_path":"' + path[: cut - 3], path[cut - 3 : cut], path[cut:] + '"}']
    out = scrub_pieces(pieces)
    joined = "".join(out)
    assert len(out) == len(pieces), out
    assert NAME.lower() not in joined.lower(), "user name left in a streamed path"
    assert json.loads(joined)["file_path"] == "C:\\Users\\user\\Projects", joined


def main():
    self_check()
    names = sorted(n for n in os.listdir(RAW) if n.endswith(".jsonl"))
    for name in names:
        with open(os.path.join(RAW, name), encoding="utf-8") as f:
            objs = sanitize_lines(f.readlines())
        lines = [dump(o) for o in objs]
        text = public_lines("claude", "\n".join(lines)) + "\n"
        if NAME and NAME.lower() in text.lower():
            sys.exit(f"{name}: user name still present after sanitizing")
        if NAME and any(NAME.lower() in t.lower() for t in joined_texts(objs)):
            sys.exit(f"{name}: user name still present in a joined stream")
        if EMAIL.search(text):
            sys.exit(f"{name}: e-mail-like string still present after sanitizing")
        with open(os.path.join(OUT, name), "w", encoding="utf-8", newline="\n") as f:
            f.write(text)
        print(f"{name}: {len(lines)} lines, {len(text)} bytes")


if __name__ == "__main__":
    main()

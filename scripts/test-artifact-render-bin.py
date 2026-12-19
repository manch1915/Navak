"""Check the shipped one-shot renderer with a prepare_display Mermaid fixture (Windows)."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import xml.etree.ElementTree as ET
import zlib


def call(exe, env, request, success, *args):
    process = subprocess.run(
        [str(exe), *args], input=request, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        timeout=55, env=env, creationflags=subprocess.CREATE_NO_WINDOW, check=False,
    )
    assert len(process.stdout) <= 6 * 1024 * 1024 and len(process.stdout.splitlines()) == 1
    reply = json.loads(process.stdout)
    assert process.returncode == (0 if success else 1), (process.returncode, reply.get("error"))
    assert reply.get("ok") is success, str(reply)[:250]
    if not success:
        assert set(reply) == {"ok", "error"} and 0 < len(reply["error"]) <= 512
    assert not list(Path(env["TEMP"]).iterdir()), "private WebView2 files remain after process exit"
    return reply


def check(exe, prepared_index):
    label = prepared_index.parent.name
    assert prepared_index.name == "index.html" and re.fullmatch("[0-9a-f]{32}", label)
    with tempfile.TemporaryDirectory(prefix="navak-installed-render-") as workspace:
        root = Path(workspace)
        temp = root / "temp"
        temp.mkdir()
        env = dict(os.environ, NAVAK_HOME=str(root), TEMP=str(temp), TMP=str(temp))
        folder = root / "data/artifacts/library-v1/render" / label
        folder.mkdir(parents=True)
        digest = hashlib.sha256(prepared_index.read_bytes()).hexdigest()
        def frame(op, sha256=digest):
            return json.dumps({"op": op, "page": label, "sha256": sha256}).encode()
        call(exe, env, frame("svg"), False, "--url")
        call(exe, env, frame("cdp"), False)
        call(exe, env, json.dumps({"op": "svg", "page": "../outside"}).encode(), False)
        call(exe, env, b" " * 193, False)
        call(exe, env, frame("png") + frame("svg"), False)
        call(exe, env, frame("svg"), False)  # missing prepared index
        (folder / "index.html").write_text("<!doctype html><html>ordinary document</html>")
        call(exe, env, frame("svg"), False)
        shutil.copyfile(prepared_index, folder / "index.html")
        call(exe, env, frame("svg", "f" * 64), False)
        dimensions = None
        for op, mime in [("svg", "image/svg+xml"), ("png", "image/png")]:
            reply = call(exe, env, frame(op), True)
            assert set(reply) == {"ok", "mime", "width", "height", "base64"} and reply["mime"] == mime
            size = (reply["width"], reply["height"])
            assert all(type(n) is int and 0 < n <= 2048 for n in size) and size[0] * size[1] <= 1048576
            raw = base64.b64decode(reply["base64"], validate=True)
            if op == "svg":
                dimensions = size
                assert len(raw) <= 524288
                svg = ET.fromstring(raw)
                assert svg.tag == "{http://www.w3.org/2000/svg}svg"
                assert (int(svg.attrib["width"]), int(svg.attrib["height"])) == size
                assert len(list(svg)) > 0
            else:
                assert size == dimensions and raw[:8] == b"\x89PNG\r\n\x1a\n"
                assert len(raw) <= 4 * 1048576 + 65536
                assert struct.unpack(">II", raw[16:24]) == size and raw[24:26] == b"\x08\x06"
                data = bytearray()
                offset = 8
                while offset < len(raw):
                    count, kind = struct.unpack(">I4s", raw[offset:offset + 8])
                    contents = raw[offset + 8:offset + 8 + count]
                    assert zlib.crc32(kind + contents) == struct.unpack_from(">I", raw, offset + 8 + count)[0]
                    if kind == b"IDAT":
                        data.extend(contents)
                    offset += count + 12
                assert offset == len(raw) and kind == b"IEND"
                rows = zlib.decompress(data)
                assert len(rows) == (size[0] * 4 + 1) * size[1] and any(rows)
        print(f"SVG/PNG {dimensions[0]}x{dimensions[1]}, rejected invalid requests, private profiles removed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("renderer", type=Path, help="installed navak-artifact-render.exe beside artifact-lib")
    parser.add_argument("index", type=Path, help="fresh Mermaid prepare_display output under its original label")
    args = parser.parse_args()
    check(args.renderer.resolve(strict=True), args.index.resolve(strict=True))

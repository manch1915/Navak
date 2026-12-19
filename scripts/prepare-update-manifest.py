"""Prepare an unsigned latest.json from a local Velopack Windows release."""

import argparse
from datetime import datetime, timezone
import hashlib
import io
import ipaddress
import json
import os
from pathlib import Path
import re
import tempfile
from urllib.parse import unquote, urlsplit
from xml.etree import ElementTree
from zipfile import BadZipFile, ZipFile

MAX_MANIFEST_BYTES = 64 * 1024


def digest(stream):
    result = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        result.update(block)
    return result.hexdigest()


def utc(text):
    try:
        value = datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    except ValueError as exc:
        raise argparse.ArgumentTypeError("expected YYYY-MM-DDTHH:MM:SSZ") from exc
    if value.strftime("%Y-%m-%dT%H:%M:%SZ") != text:
        raise argparse.ArgumentTypeError("expected whole UTC seconds")
    return value


def select_asset(releases, version):
    metadata = json.loads((releases / "releases.win.json").read_text(encoding="utf-8-sig"))
    assets = [
        row for row in metadata["Assets"]
        if row["PackageId"] == "Navak.Desktop" and row["Type"] == "Full" and row["Version"] == version
    ]
    if len(assets) != 1:
        raise ValueError("expected one full Navak.Desktop package for the requested version")
    asset = assets[0]
    name = asset["FileName"]
    if (len(name) > 100 or ".." in name
            or not re.fullmatch(r"Navak\.Desktop-[A-Za-z0-9._-]+-full\.nupkg", name)):
        raise ValueError("invalid full package filename")
    if name != f"Navak.Desktop-{version.partition('+')[0]}-full.nupkg":
        raise ValueError("the full package filename does not match the release version")
    if type(asset["Size"]) is not int or asset["Size"] <= 0 or not re.fullmatch(r"[0-9a-fA-F]{64}", asset["SHA256"]):
        raise ValueError("invalid package size or checksum in releases.win.json")
    return asset


def package_inventory(archive, version):
    entries = {}
    for entry in archive.infolist():
        key = entry.filename.casefold()
        if key in entries:
            raise ValueError("duplicate entry in the package")
        entries[key] = entry
    with archive.open(entries["navak.desktop.nuspec"]) as stream:
        metadata = ElementTree.parse(stream).getroot().find("{*}metadata")
    if metadata is None or metadata.findtext("{*}id") != "Navak.Desktop" or metadata.findtext("{*}version") != version:
        raise ValueError("the package identity differs from releases.win.json")

    inventory = entries["lib/app/sha256sums"]
    checked = set()
    with archive.open(inventory) as stream, io.TextIOWrapper(stream, encoding="utf-8-sig") as rows:
        for row in rows:
            checksum, separator, name = row.rstrip("\r\n").partition("  ")
            if (not separator or not re.fullmatch(r"[0-9A-Fa-f]{64}", checksum)
                    or "\\" in name or ":" in name or any(p in ("", ".", "..") for p in name.split("/"))):
                raise ValueError("invalid row in the package inventory")
            key = name.casefold()
            if key in checked or key == "sha256sums":
                raise ValueError("duplicate or self-referential inventory row")
            with archive.open(entries["lib/app/" + key]) as payload:
                if digest(payload) != checksum.lower():
                    raise ValueError("a packaged file differs from SHA256SUMS")
            checked.add(key)
    if not checked:
        raise ValueError("empty package inventory")
    with archive.open(inventory) as stream:
        return {"name": "SHA256SUMS", "size": inventory.file_size, "sha256": digest(stream)}


def check_url_host(parts):
    if parts.netloc.startswith("["):
        if "%" in parts.hostname:
            raise ValueError("invalid HTTPS IPv6 host")
        ipaddress.IPv6Address(parts.hostname)
        return
    # URL parsers decode host escapes before testing domain characters.
    host = unquote(parts.hostname, errors="strict").translate(str.maketrans("。．｡", "..."))
    labels = []
    for label in host.split("."):
        if label.lower().startswith("xn--"):
            decoded = label[4:].encode("ascii").decode("punycode")
            if not decoded or decoded.isascii():
                raise ValueError("invalid HTTPS internationalized domain")
            decoded.encode("idna")
        labels.append(label.encode("idna").decode("ascii").lower() if not label.isascii() else label.lower())
    host = ".".join(labels)
    if any(ord(c) <= 32 or ord(c) == 127 or c in "#%/:<>?@[\\]^|" for c in host):
        raise ValueError("invalid HTTPS domain")
    if len(labels) > 1 and not labels[-1]:
        labels.pop()
    if not re.fullmatch(r"[0-9]+|0x[0-9a-f]*", labels[-1]):
        return
    # The download client's URL parser treats a numeric final label as an IPv4
    # address, including shortened, octal and hexadecimal representations.
    if len(labels) > 4:
        raise ValueError("invalid HTTPS IPv4 host")
    for index, label in enumerate(labels):
        if re.fullmatch(r"0x[0-9a-f]*", label):
            digits, radix = label[2:], 16
        elif re.fullmatch(r"0[0-7]*", label):
            digits, radix = label, 8
        elif re.fullmatch(r"[1-9][0-9]*", label):
            digits, radix = label, 10
        else:
            raise ValueError("invalid HTTPS IPv4 host")
        digits = digits.lstrip("0") or "0"
        limit = 256 if index < len(labels) - 1 else 256 ** (5 - len(labels))
        if len(digits) > 11 or int(digits, radix) >= limit:
            raise ValueError("invalid HTTPS IPv4 host")


def prepare(releases, version, package_url, published, expires):
    try:
        parts = urlsplit(package_url)
        port = parts.port
    except ValueError as exc:
        raise ValueError("invalid HTTPS package URL") from exc
    if (parts.scheme != "https" or not parts.hostname or parts.username is not None
            or parts.password is not None or port == 0 or "#" in package_url or "\\" in package_url
            or any(c.isspace() or ord(c) < 32 or ord(c) == 127 for c in package_url)):
        raise ValueError("expected an HTTPS package URL without credentials or a fragment")
    check_url_host(parts)
    core = r"(0|[1-9]\d*)"
    match = re.fullmatch(rf"{core}\.{core}\.{core}(?:-([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*))?(?:\+[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*)?", version, re.ASCII)
    if (not match or any(len(n) > 20 or int(n) >= (1 << 64) for n in match.group(1, 2, 3))
            or any(s.isdigit() and len(s) > 1 and s.startswith("0") for s in (match[4] or "").split("."))):
        raise ValueError("expected a semantic release version")
    if expires <= published:
        raise ValueError("expiry must follow publication")
    asset = select_asset(releases, version)
    with (releases / asset["FileName"]).open("rb") as source:
        size = os.fstat(source.fileno()).st_size
        checksum = digest(source)
        if size != asset["Size"] or checksum != asset["SHA256"].lower():
            raise ValueError("the package differs from releases.win.json")
        source.seek(0)
        with ZipFile(source) as archive:
            inventory = package_inventory(archive, version)
    return {
        "format": 1, "version": version, "channel": "stable",
        "pub_date": published.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "expires": expires.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "package": {"name": asset["FileName"], "url": package_url, "size": size, "sha256": checksum},
        "files": [inventory],
    }


def manifest_bytes(manifest):
    return (json.dumps(manifest, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def staged_bytes(path):
    with path.open("rb") as stream:
        data = stream.read(MAX_MANIFEST_BYTES + 1)
    if len(data) > MAX_MANIFEST_BYTES:
        raise ValueError("existing latest.json exceeds the update client limit")
    return data


def require_same_manifest(dest, manifest, data, reuse_publication):
    previous = staged_bytes(dest)
    if previous == data:
        return
    if reuse_publication:
        # Concurrent preparations can choose different whole seconds. Reuse the
        # winner's date only if it produces precisely the bytes already published.
        published = json.loads(previous)["pub_date"]
        if (utc(published) < utc(manifest["expires"])
                and manifest_bytes({**manifest, "pub_date": published}) == previous):
            return
    raise ValueError("this staging directory contains a different latest.json")


def write_manifest(directory, manifest, *, reuse_publication=False):
    directory.mkdir(exist_ok=True, parents=True)
    dest = directory / "latest.json"
    data = manifest_bytes(manifest)
    if len(data) > MAX_MANIFEST_BYTES:
        raise ValueError("latest.json exceeds the update client limit")
    if dest.exists():
        require_same_manifest(dest, manifest, data, reuse_publication)
        return dest
    if (directory / "latest.json.minisig").exists():
        raise ValueError("this staging directory has a signed manifest; select a fresh output directory")
    temp = None
    try:
        with tempfile.NamedTemporaryFile(dir=directory, prefix=".latest-", delete=False) as stream:
            temp = Path(stream.name)
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        try:
            if os.name == "nt":
                os.rename(temp, dest)  # Windows refuses an existing destination.
            else:
                os.link(temp, dest)
        except FileExistsError:
            require_same_manifest(dest, manifest, data, reuse_publication)
    finally:
        if temp is not None:
            temp.unlink(missing_ok=True)
    return dest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release_directory", type=Path, help="directory containing releases.win.json and the full .nupkg")
    parser.add_argument("--version", required=True)
    parser.add_argument("--package-url", required=True, help="HTTPS URL that will serve the full package")
    parser.add_argument("--expires", required=True, type=utc, metavar="UTC")
    parser.add_argument("--published", type=utc, metavar="UTC", help="publication time, defaults to the existing manifest date or to now for a new stage")
    parser.add_argument("--output-directory", type=Path, help="defaults to the release directory")
    args = parser.parse_args()
    directory = args.output_directory or args.release_directory
    try:
        published = args.published
        if published is None and (directory / "latest.json").exists():
            previous = directory / "latest.json"
            stored = json.loads(staged_bytes(previous))
            published = utc(stored["pub_date"])
        published = published or datetime.now(timezone.utc).replace(microsecond=0)
        manifest = prepare(args.release_directory, args.version, args.package_url, published, args.expires)
        dest = write_manifest(directory, manifest, reuse_publication=args.published is None)
    except KeyError:
        parser.exit(2, "prepare-update-manifest: incomplete release index, package or inventory\n")
    except (ValueError, TypeError, OSError, BadZipFile, ElementTree.ParseError, argparse.ArgumentTypeError) as exc:
        parser.exit(2, f"prepare-update-manifest: {exc}\n")
    print(f"Prepared {dest} for Navak {args.version} ({manifest['package']['size']} bytes).")


if __name__ == "__main__":
    main()

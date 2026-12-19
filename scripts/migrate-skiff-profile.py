#!/usr/bin/env python3
"""Copy a stopped Skiff profile to a new Navak profile on the same computer."""
import argparse
from contextlib import ExitStack, closing, contextmanager
from dataclasses import dataclass
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time

RECEIPT = ".navak-migration-v1"
DATABASES = {"skiff.db": "navak.db", "skiff-installation.sqlite3": "navak-installation.sqlite3"}
SQLITE_HEADER = b"SQLite format 3\x00"


@dataclass(frozen=True)
class Layout:
    config: Path
    data: Path
    state: Path


def layout(brand, env, platform):
    override = env.get(brand.upper() + "_HOME")
    if override:
        home = Path(override).absolute()
        return Layout(home / "config", home / "data", home / "data")
    if platform == "win32":
        return Layout(Path(env["APPDATA"]) / brand, Path(env["LOCALAPPDATA"]) / brand,
                      Path(env["LOCALAPPDATA"]) / brand)
    home = Path(env["HOME"]) if env.get("HOME") else None
    if platform == "darwin" and home and home.is_absolute():
        base = home / "Library/Application Support" / brand
        return Layout(base / "config", base / "data", base / "data")
    if platform != "linux":
        raise ValueError("Unsupported platform or missing absolute HOME.")

    def xdg(name, default):
        path = Path(env.get(name, ""))
        if path.is_absolute():
            return path / brand.lower()
        if not home or not home.is_absolute():
            raise ValueError("Set absolute XDG directories or HOME.")
        return home / default / brand.lower()
    return Layout(xdg("XDG_CONFIG_HOME", ".config"), xdg("XDG_DATA_HOME", ".local/share"),
                  xdg("XDG_STATE_HOME", ".local/state"))


def validate_path(path):
    for entry in (*reversed(path.parents), path):
        if not os.path.lexists(entry):
            continue
        meta = entry.lstat()
        if stat.S_ISLNK(meta.st_mode) or getattr(meta, "st_file_attributes", 0) & 0x400:
            raise ValueError(f"Link or reparse point requires manual review: {entry}")


def stopped():
    processes = {"skiff", "skiff-app", "skiff-engine", "skiff-browser-host",
                 "navak", "navak-app", "navak-engine", "navak-browser-host"}
    if sys.platform == "win32":
        from windows_profile_credentials import process_images
        names = process_images()
    else:
        result = subprocess.run(["/bin/ps", "-A", "-o", "comm="], check=True, stdout=subprocess.PIPE)
        names = (Path(line.strip()).name for line in os.fsdecode(result.stdout).splitlines())
    if any(name.lower().removesuffix(".exe") in processes for name in names):
        raise ValueError("Close Skiff and Navak and stop their engines before migration.")


def credential_prefixes(env):
    a, b = (env.get(k + "_SECRET_PREFIX") for k in ("SKIFF", "NAVAK"))
    if bool(a) != bool(b):
        raise ValueError("Set both credential prefixes to separate namespaces, or leave both unset.")
    if not a and (env.get("SKIFF_HOME") or env.get("NAVAK_HOME")) and sys.platform == "win32":
        raise ValueError("A portable Windows profile needs both explicit credential prefixes. "
                         "set Skiff/ and Navak/ only to migrate the default per-user credentials.")
    a, b = a or "Skiff/", b or "Navak/"
    if (any("*" in p or not p.endswith("/") or p == "/" for p in (a, b))
            or a.casefold().startswith(b.casefold()) or b.casefold().startswith(a.casefold())):
        raise ValueError("Credential prefixes must be separate, nonempty names ending in /.")
    return a, b


def comparable_path(value):
    text = os.path.normpath(value)
    if os.name == "nt" and text.startswith("\\\\?\\"):
        rest = text[4:]
        if rest[:4].lower() == "unc\\":
            text = "\\\\" + rest[4:]
        elif re.match(r"^[A-Za-z]:\\", rest):
            text = rest
    return Path(text)


def relocated(value, old, new):
    if not isinstance(value, str):
        return value
    path = comparable_path(value)
    if path.is_absolute():
        for source, target in ((old.data, new.data), (old.config, new.config), (old.state, new.state)):
            root = comparable_path(source)
            if path.is_relative_to(root):
                result = str(target / path.relative_to(root))
                if os.name == "nt" and value.startswith("\\\\?\\") and not result.startswith("\\\\?\\"):
                    if result.startswith("\\\\"):
                        return "\\\\?\\UNC\\" + result[2:]
                    return "\\\\?\\" + result
                return result
    return value


def convert_catalog(db, old, new):
    for table, identity, fields in (
        ("sessions", "id", ("transcript_path", "cwd")), ("projects", "id", ("path",)),
        ("outbox", "id", ("cwd",)),
    ):
        columns = {r[1] for r in db.execute(f"PRAGMA table_info({table})")}
        if not columns:
            continue
        if table == "sessions":
            db.execute("UPDATE sessions SET origin='navak' WHERE origin='skiff'")
        for column in fields:
            if column in columns:
                for key, before in db.execute(f"SELECT {identity},{column} FROM {table} "
                                              f"WHERE {column} IS NOT NULL"):
                    after = relocated(before, old, new)
                    if after != before:
                        db.execute(f"UPDATE {table} SET {column}=? WHERE {identity}=?", (after, key))


def databases(path, old):
    if path.parent == old.data and path.name in DATABASES:
        return True
    private = old.data / "provider-sessions"
    return (path.parent.parent == private and re.fullmatch(r"[a-f0-9]{64}", path.parent.name)
            and re.fullmatch(r"(state|logs)_[0-9]+[.]sqlite", path.name))


def sqlite_copy(source, target, old, new):
    busy_since = None

    def progress(status, _remaining, _total):
        nonlocal busy_since
        if status in (sqlite3.SQLITE_BUSY, sqlite3.SQLITE_LOCKED):
            if busy_since is None:
                busy_since = time.monotonic()
            if time.monotonic() - busy_since > 5:
                raise ValueError("SQLite is busy. Stop both applications and retry.")
        else:
            busy_since = None

    with closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as src:
        with closing(sqlite3.connect(target)) as dst:
            src.backup(dst, pages=1024, progress=progress)
            with dst:
                if source == old.data / "skiff.db":
                    convert_catalog(dst, old, new)
                elif source.name.startswith("state_"):
                    columns = {r[1] for r in dst.execute("PRAGMA table_info(threads)")}
                    for field in ("rollout_path", "cwd"):
                        if {"id", field} <= columns:
                            for key, path in dst.execute(f"SELECT id,{field} FROM threads"):
                                after = relocated(path, old, new)
                                if path != after:
                                    dst.execute(f"UPDATE threads SET {field}=? WHERE id=?", (after, key))
            if dst.execute("PRAGMA quick_check").fetchone() != ("ok",):
                raise ValueError(f"SQLite integrity check failed: {source.name}")


def copy_tree(source, target, old, new):
    for entry in source.iterdir():
        name = entry.name
        if ((source in (old.data, old.state) and name == "run")
                or (source == old.data and name == "renderer-temp-v1")):
            continue
        if name == RECEIPT:
            raise ValueError("Unexpected migration receipt in the source profile.")
        validate_path(entry)
        child = target / (DATABASES.get(name, name) if source == old.data else name)
        if child.exists():
            raise ValueError(f"Source contains colliding names: {name}")
        if entry.is_dir():
            if source == old.data and name == "worktrees" and any(entry.iterdir()):
                raise ValueError("Finish or move managed Git worktrees with Git before migration.")
            if source == old.data and name == "credentials" and sys.platform == "linux":
                # A Secret Service profile has an external identity. The Linux helper imports
                # its secrets into a new identity. An encrypted vault also gets a separate guard.
                continue
            child.mkdir(mode=0o700)
            copy_tree(entry, child, old, new)
            continue
        if not entry.is_file():
            raise ValueError(f"Special file requires manual review: {entry}")
        if any(name.endswith(suffix) for suffix in ("-wal", "-shm", "-journal")):
            main = entry.with_name(name.rsplit("-", 1)[0])
            if databases(main, old):
                validate_path(main)
                if not main.is_file():
                    raise ValueError(f"SQLite sidecar has no main database: {name}")
                continue
        if databases(entry, old):
            with entry.open("rb") as f:
                if f.read(16) != SQLITE_HEADER:
                    raise ValueError(f"Invalid SQLite database: {name}")
            sqlite_copy(entry, child, old, new)
        else:
            shutil.copy2(entry, child)


@contextmanager
def lock(path):
    validate_path(path)
    flags = os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0)
    with os.fdopen(os.open(path, flags, 0o600), "r+b") as f:
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def migrate(old, new, prefixes, apply, check_stopped=stopped, linux_helper=None):
    check_stopped()
    pairs = list(dict.fromkeys(zip((old.config, old.data, old.state),
                                   (new.config, new.data, new.state))))
    if len({a for a, _ in pairs}) != len(pairs) or len({b for _, b in pairs}) != len(pairs):
        raise ValueError("Ambiguous source or destination layout.")
    for pair in pairs:
        for path in pair:
            validate_path(path)
            if not path.is_absolute() or ".." in path.parts:
                raise ValueError("Profile paths must be absolute and normalized.")
    for source, _ in pairs:
        for _, target in pairs:
            if source.is_relative_to(target) or target.is_relative_to(source):
                raise ValueError("Skiff and Navak must use separate profiles.")
    for side in zip(*pairs):
        if any(a != b and a.is_relative_to(b) for a in side for b in side):
            raise ValueError("Overlapping roots on the same side require manual review.")
    for _, dest in pairs:
        if dest.exists() and not dest.is_dir():
            raise ValueError(f"Destination is not a directory: {dest}")
    if not any(source.is_dir() for source, _ in pairs):
        raise ValueError("No Skiff profile found.")
    if sys.platform == "linux" and (old.data / "credentials/vault.bin").exists():
        location = Path(os.environ.get("CREDENTIALS_DIRECTORY", ""))
        if not location.is_absolute():
            raise ValueError("An encrypted vault requires an external absolute CREDENTIALS_DIRECTORY.")
        validate_path(location)
        if any(root.is_relative_to(location) or location.is_relative_to(root)
               for pair in pairs for root in pair):
            raise ValueError("The master key must stay outside both profiles.")
    manifest = json.dumps({"roots": [[str(a), str(b)] for a, b in pairs], "prefixes": prefixes},
                          ensure_ascii=True, sort_keys=True)
    identity = hashlib.sha256(manifest.encode()).hexdigest()
    for source, dest in pairs:
        if not source.exists() and dest.exists():
            raise ValueError(f"An existing Navak directory would mix unrelated profiles: {dest}")
    existing = [(a, b) for a, b in pairs if a.exists()]
    def pending():
        result = []
        for source, dest in existing:
            if not dest.exists():
                result.append((source, dest))
                continue
            receipt = dest / RECEIPT
            validate_path(receipt)
            if not receipt.is_file() or receipt.read_text("ascii") != identity:
                raise ValueError(f"Destination already exists. Back it up and use a new path: {dest}")
        return result

    def win_secrets(write):
        if sys.platform == "win32":
            from windows_profile_credentials import transfer
            return transfer(*prefixes, write)
        return 0

    remaining = pending()
    if not remaining:
        print("This profile was already migrated.")
        return
    if not apply:
        count = win_secrets(False)
        credentials = f" and {count} Windows credentials" if sys.platform == "win32" else ""
        print(f"Preflight: {len(remaining)} profile directories{credentials}. Use --apply for the offline copy.")
        return
    with ExitStack() as stack:
        lock_dir = new.data.parent
        lock_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
        stack.enter_context(lock(lock_dir / ".navak-profile-migration.lock"))
        remaining = pending()
        if not remaining:
            return
        win_secrets(False)
        stages = []
        for source, dest in remaining:
            dest.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            stage = Path(stack.enter_context(tempfile.TemporaryDirectory(
                dir=dest.parent, prefix=".navak-migrate-")))
            copy_tree(source, stage, old, new)
            stages.append((source, stage, dest))
        check_stopped()
        if sys.platform == "linux" and (old.data / "credentials").exists():
            for source, stage, _ in stages:
                if source == old.data:
                    if not linux_helper:
                        raise ValueError("Use --linux-cli /absolute/path/to/navak to import Linux credentials.")
                    directory = source / "credentials"
                    validate_path(directory)
                    def private(path, mode):
                        validate_path(path)
                        metadata = path.lstat()
                        if (not mode(metadata.st_mode) or metadata.st_uid != os.geteuid()
                                or metadata.st_mode & 0o077 or (mode == stat.S_ISREG and metadata.st_nlink != 1)):
                            raise ValueError("Linux credentials require a private owner-controlled directory and files.")
                    private(directory, stat.S_ISDIR)
                    with tempfile.TemporaryDirectory(dir=stage.parent, prefix=".navak-vault-") as tmp:
                        snapshot = Path(tmp) / "credentials"
                        snapshot.mkdir(mode=0o700)
                        guard = directory / "profile.guard"
                        private(guard, stat.S_ISREG)
                        shutil.copy2(guard, snapshot / guard.name)
                        vault = directory / "vault.bin"
                        if os.path.lexists(vault):
                            private(vault, stat.S_ISREG)
                            shutil.copy2(vault, snapshot / vault.name)
                        else:
                            # Keep the keyring's profile ID. Distinct target prefixes isolate both
                            # applications and make retries find already copied records.
                            (stage / "credentials").mkdir(mode=0o700)
                            shutil.copy2(guard, stage / "credentials/profile.guard")
                        cmd = [str(linux_helper), "import-skiff-credentials", str(Path(tmp)), str(stage), *prefixes]
                        subprocess.run(cmd, check=True)
        count = win_secrets(True)
        for _, stage, dest in stages:
            (stage / RECEIPT).write_text(identity, encoding="ascii")
            if os.path.lexists(dest):
                raise ValueError("A destination appeared while migrating. Stop both applications and retry.")
            stage.rename(dest)
        credentials = f" and verified {count} Windows credentials" if sys.platform == "win32" else ""
        print(f"Copied {len(stages)} profile directories{credentials}.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apply", action="store_true", help="perform the offline migration")
    parser.add_argument("--linux-cli", type=Path, help="absolute path to the new Navak Linux CLI")
    args = parser.parse_args()
    if args.linux_cli and not args.linux_cli.is_absolute():
        parser.error("--linux-cli requires an absolute path")
    if sys.version_info < (3, 10) or sqlite3.sqlite_version_info < (3, 37):
        parser.error("Python 3.10+ with SQLite 3.37+ is required to read the session database")
    old, new = [layout(brand, os.environ, sys.platform) for brand in ("Skiff", "Navak")]
    migrate(old, new, credential_prefixes(os.environ), args.apply, linux_helper=args.linux_cli)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, sqlite3.Error, KeyError, subprocess.SubprocessError) as error:
        sys.exit(f"Migration stopped: {error}")

"""Install the beta package on its native runner and exercise its installed programs."""

import argparse
import configparser
import os
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
OK = "NAVAK_DESKTOP_SMOKE_OK"


def run(*args, **kwargs):
    return subprocess.run(args, check=True, text=True, **kwargs)


def installed_linux(package, version):
    # Run on a fresh hosted runner; never replace an existing installation.
    existing = subprocess.run(["dpkg-query", "-W", "-f=${Status}", "navak-desktop"],
                              text=True, capture_output=True)
    if existing.returncode == 0:
        raise RuntimeError("navak-desktop already registered with dpkg")
    if run("dpkg-deb", "-f", package, "Package", capture_output=True).stdout.strip() != "navak-desktop":
        raise ValueError("unexpected package name")
    run("sudo", "apt-get", "install", "--no-install-recommends", "-y", package)
    found = run("dpkg-query", "-W", "-f=${Status} ${Version} ${Architecture}", "navak-desktop",
                capture_output=True).stdout
    if found != f"install ok installed {version} amd64":
        raise ValueError(f"unexpected installed package: {found}")
    entry = Path("/usr/share/applications/org.navak.Desktop.desktop")
    run("desktop-file-validate", entry)
    ini = configparser.ConfigParser(interpolation=None)
    ini.read(entry)
    app = Path(ini["Desktop Entry"]["Exec"])
    if app != Path("/usr/bin/navak-desktop") or ini["Desktop Entry"].getboolean("Terminal"):
        raise ValueError("desktop entry does not open the installed native window")
    size = run("dpkg-query", "-W", "-f=${Installed-Size}", "navak-desktop", capture_output=True).stdout
    programs = ("navak", "navak-engine", "navak-desktop")
    if not size.isdigit() or int(size) * 1024 < sum(app.with_name(name).stat().st_size for name in programs):
        raise ValueError("registered installed size is smaller than the installed programs")
    return app


def installed_macos(package, version, temp):
    run("hdiutil", "verify", package)
    volume = temp / "volume"
    volume.mkdir()
    run("hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", volume, package)
    app = temp / "Applications/Navak Desktop.app"
    try:
        if os.readlink(volume / "Applications") != "/Applications":
            raise ValueError("disk image lost its Applications installation target")
        if not (volume / ".DS_Store").is_file() or not (volume / "How to install.txt").is_file():
            raise ValueError("disk image lost its Finder layout or installation instructions")
        if (volume / ".background.jpg").read_bytes() != (ROOT / "assets/windows/installer.jpg").read_bytes():
            raise ValueError("disk image lost its installation artwork")
        app.parent.mkdir()
        run("ditto", volume / app.name, app)
    finally:
        run("hdiutil", "detach", volume)
    run("codesign", "--verify", "--deep", "--strict", app)
    signature = run("codesign", "-dvv", app, capture_output=True).stderr
    if "Signature=adhoc" not in signature.splitlines():
        raise ValueError("the package signature does not match its ad-hoc label")
    with (app / "Contents/Info.plist").open("rb") as stream:
        info = plistlib.load(stream)
    if (info["CFBundleShortVersionString"], info["CFBundleExecutable"]) != (version, "navak-desktop"):
        raise ValueError("unexpected application version or bundle executable")
    if not (app / "Contents/Resources" / info["CFBundleIconFile"]).is_file():
        raise ValueError("application bundle has no icon")
    return app / "Contents/MacOS" / info["CFBundleExecutable"]


def smoke_window(program, temp):
    home = temp / "home"
    home.mkdir(mode=0o700)
    workspace = home / "workspace"
    workspace.mkdir()
    fixture = home / "codex-fixture"
    shutil.copyfile(ROOT / "crates/navak-desktop-ui/tests/fixtures/codex", fixture)
    fixture.chmod(0o700)
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home), "LANG": "en_US.UTF-8",
           "CODEX_HOME": str(home / ".codex"), "NAVAK_HOME": str(home / ".navak"),
           "NAVAK_CODEX_BIN": str(fixture), "NAVAK_SMOKE_WORKSPACE": str(workspace),
           "NAVAK_TEST_OFFSCREEN": "1", "TMPDIR": str(temp / "tmp")}
    Path(env["TMPDIR"]).mkdir(mode=0o700)
    Path(env["CODEX_HOME"]).mkdir(mode=0o700)
    args = ["--smoke-offscreen"]
    binary = [str(program), *args]
    if sys.platform == "linux":
        env.update(GDK_BACKEND="x11", LANG="C.UTF-8")
        # Ubuntu's xvfb-run redirects the child's stderr to stdout. Keep toolkit
        # diagnostics separate so only the application's exact marker can pass.
        binary = ["dbus-run-session", "--", "xvfb-run", "-a", "/bin/sh", "-c",
                  'log=$1; shift; exec "$@" 2>"$log"', "navak-smoke",
                  str(temp / "gtk.stderr"), *binary]

    reply = subprocess.run(binary, env=env, cwd=workspace, timeout=90,
                           text=True, capture_output=True)
    if reply.returncode or reply.stdout.splitlines() != [OK]:
        log = temp / "gtk.stderr"
        detail = log.read_text(errors="replace") if log.exists() else ""
        raise AssertionError(f"installed app did not confirm the conversation: {reply!r}\n{detail}")
    # A missing Codex executable must not manufacture a successful conversation.
    missing = {**env, "NAVAK_CODEX_BIN": str(home / "missing-codex")}
    rejected = subprocess.run(binary, env=missing, cwd=workspace, timeout=90,
                              text=True, capture_output=True)
    if rejected.returncode == 0 or OK in rejected.stdout.splitlines():
        raise AssertionError("installed app reported success without the requested executable")
    if sys.platform == "darwin":
        # Finder's launcher reports launch success separately from the child's exit.
        # A fresh output file and the UI marker establish the result of this launch.
        stdout = temp / "finder.stdout"
        stderr = temp / "finder.stderr"
        run("open", "-n", "-W", "-g", "-j", "-a", program.parents[2],
            "--stdout", stdout, "--stderr", stderr,
            *(arg for key, value in env.items() for arg in ("--env", f"{key}={value}")),
            "--args", *args, cwd=workspace, env=env, timeout=90)
        if stdout.read_text().splitlines() != [OK]:
            raise AssertionError(f"installed bundle launch failed: {stderr.read_text()}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    parser.add_argument("version")
    args = parser.parse_args()
    package = args.package.resolve(strict=True)
    system = (sys.platform, platform.machine())
    if system not in (("darwin", "arm64"), ("linux", "x86_64")):
        parser.error("expected native Apple silicon or Ubuntu amd64")
    parent = "/private/tmp" if sys.platform == "darwin" else "/tmp"
    with tempfile.TemporaryDirectory(prefix="nv-", dir=parent) as directory:
        temp = Path(directory)
        app = (installed_macos(package, args.version, temp) if sys.platform == "darwin"
               else installed_linux(package, args.version))
        docs = (app.parent.parent / "Resources/Licenses" if sys.platform == "darwin"
                else Path("/usr/share/doc/navak-desktop"))
        if not (docs / "THIRD-PARTY-LICENSES.html").is_file():
            raise ValueError("installed package is missing the license index named by NOTICE")
        for name in ("navak-desktop", "navak", "navak-engine"):
            result = run(app.with_name(name), "--version", capture_output=True)
            if result.stdout.split() != [name, args.version]:
                raise ValueError(f"unexpected installed version: {result.stdout!r}")
        run(sys.executable, ROOT / "scripts/verify-unix-foreground.py", app.parent, timeout=180)
        smoke_window(app, temp)
        print(f"PASS {system}: installed native window displayed both fixture turns "
              "and rejected the missing CLI", flush=True)
        if sys.platform == "linux":
            run("sudo", "apt-get", "remove", "-y", "navak-desktop")
            if app.exists() or app.with_name("navak-engine").exists() or app.with_name("navak").exists():
                raise AssertionError("installed binaries remained after package removal")


if __name__ == "__main__":
    main()

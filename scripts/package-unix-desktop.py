"""Assemble a native desktop package from the three matching release binaries."""

import argparse
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ("navak-desktop", "navak", "navak-engine")
CRATES = ("navak-desktop-ui", "navak-cli", "navak-engine")


def run(*args, **kwargs):
    return subprocess.run(args, check=True, text=True, **kwargs)


def copy_programs(source, target):
    target.mkdir(parents=True)
    for name in PROGRAMS:
        output = target / name
        shutil.copyfile(source / name, output)
        output.chmod(0o755)


def copy_notices(source, target):
    target.mkdir(parents=True)
    for name in ("LICENSE", "NOTICE"):
        shutil.copyfile(ROOT / name, target / name)
    links = []
    for crate in CRATES:
        name = f"{crate}-licenses.html"
        path = source / name
        if not path.stat().st_size:
            raise ValueError(f"empty license report: {path}")
        shutil.copyfile(path, target / name)
        links.append((name, f"{crate} dependencies"))
    if platform.system() == "Linux":
        for system_file, name, label in (
            ("/usr/share/doc/libgtk-4-1/copyright", "gtk-copyright.txt", "GTK 4"),
            ("/usr/share/doc/libglib2.0-0t64/copyright", "glib-copyright.txt", "GLib, GObject and GIO"),
            ("/usr/share/common-licenses/LGPL-2.1", "LGPL-2.1.txt", "GNU Lesser General Public License 2.1"),
        ):
            shutil.copyfile(system_file, target / name)
            links.append((name, label))
    items = "\n".join(f'<li><a href="{name}">{label}</a></li>' for name, label in links)
    (target / "THIRD-PARTY-LICENSES.html").write_text(
        '<!doctype html><html lang="en"><meta charset="utf-8"><title>Navak licenses</title>\n'
        f"<h1>Third-party components used by Navak</h1>\n<ul>\n{items}\n</ul></html>\n",
        encoding="utf-8",
    )


def debian(stage, binaries, notices, out, version):
    if platform.machine() != "x86_64" or run(
        "dpkg", "--print-architecture", capture_output=True
    ).stdout.strip() != "amd64":
        raise ValueError("build this package on Ubuntu amd64")
    root = stage / "package"
    installed = root / "usr/bin"
    copy_programs(binaries, installed)
    for name in PROGRAMS:
        header = run("readelf", "-h", installed / name, capture_output=True,
                     env={**os.environ, "LC_ALL": "C"}).stdout
        if not re.search(r"Class:\s+ELF64\s", header) or not re.search(
            r"Machine:\s+Advanced Micro Devices X86-64\s", header
        ):
            raise ValueError(f"wrong Linux executable architecture: {name}")
    copy_notices(notices, root / "usr/share/doc/navak-desktop")
    share = root / "usr/share"
    desktop = share / "applications/org.navak.Desktop.desktop"
    desktop.parent.mkdir()
    shutil.copyfile(ROOT / "assets/desktop" / desktop.name, desktop)
    run("desktop-file-validate", desktop)
    icon = share / "icons/hicolor/scalable/apps/org.navak.Desktop.svg"
    icon.parent.mkdir(parents=True)
    shutil.copyfile(ROOT / "site/public/favicon.svg", icon)

    # Resolve versioned runtime requirements from the actual linked ELF files.
    control = stage / "debian/control"
    control.parent.mkdir()
    control.write_text("Source: navak-desktop\nSection: devel\nPriority: optional\n"
                       "Maintainer: Navak maintainers <manch1915@users.noreply.github.com>\n"
                       "Standards-Version: 4.6.2\n\nPackage: navak-desktop\nArchitecture: amd64\n"
                       "Description: Native desktop client for the local Codex CLI\n")
    deps = run("dpkg-shlibdeps", "-O", *(installed / name for name in PROGRAMS),
               cwd=stage, capture_output=True).stdout.strip()
    if not deps.startswith("shlibs:Depends=") or not deps.partition("=")[2]:
        raise ValueError("dpkg-shlibdeps returned no runtime dependencies")
    installed_kib = sum(
        (entry.stat().st_size + 1023) // 1024 if entry.is_file() else 1
        for entry in root.rglob("*")
    )
    metadata = root / "DEBIAN"
    metadata.mkdir()
    (metadata / "control").write_text(
        f"Package: navak-desktop\nVersion: {version}\nSection: devel\nPriority: optional\n"
        f"Architecture: amd64\nInstalled-Size: {installed_kib}\nDepends: {deps.partition('=')[2]}\n"
        "Maintainer: Navak maintainers <manch1915@users.noreply.github.com>\n"
        "Homepage: https://github.com/manch1915/Navak\n"
        "Description: Navak Desktop beta for the local Codex CLI\n"
        " Includes the native chat window, console client and foreground engine.\n"
    )
    package = out / f"navak-desktop_{version}_amd64.deb"
    run("dpkg-deb", "--root-owner-group", "--build", root, package)
    return package


def macos(stage, binaries, notices, out, version):
    if platform.machine() != "arm64":
        raise ValueError("build this disk image on Apple silicon")
    import dmgbuild

    disk = stage / "disk"
    app = disk / "Navak Desktop.app"
    contents = app / "Contents"
    installed = contents / "MacOS"
    resources = contents / "Resources"
    copy_programs(binaries, installed)
    for name in PROGRAMS:
        arch = run("lipo", "-archs", installed / name, capture_output=True).stdout.strip()
        if arch != "arm64":
            raise ValueError(f"{name}: expected arm64, got {arch!r}")
        libraries = run("otool", "-L", installed / name, capture_output=True).stdout.splitlines()[1:]
        for line in libraries:
            library = line.strip().split(" (compatibility version", 1)[0]
            if not library.startswith(("/usr/lib/", "/System/Library/")):
                raise ValueError(f"{name} requires an unbundled runtime library: {library}")
    copy_notices(notices, resources / "Licenses")
    icons = stage / "Navak.iconset"
    icons.mkdir()
    for size in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            pixels = size * scale
            if pixels <= 512:
                name = f"icon_{size}x{size}{'@2x' if scale == 2 else ''}.png"
                run("sips", "-z", str(pixels), str(pixels),
                    ROOT / "web/phone/icon-512.png", "--out", icons / name, stdout=subprocess.DEVNULL)
    run("iconutil", "-c", "icns", icons, "-o", resources / "Navak.icns")
    with (contents / "Info.plist").open("wb") as stream:
        plistlib.dump({
            "CFBundleDevelopmentRegion": "en", "CFBundleExecutable": "navak-desktop",
            "CFBundleIdentifier": "org.navak.desktop", "CFBundleName": "Navak Desktop",
            "CFBundleIconFile": "Navak.icns", "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": version, "CFBundleVersion": version,
            "LSMinimumSystemVersion": "15.0", "NSHighResolutionCapable": True,
        }, stream)
    # No certificate identity, notarization service or user keychain is required.
    for name in ("navak", "navak-engine"):
        run("codesign", "--force", "--sign", "-", installed / name)
    run("codesign", "--force", "--sign", "-", app)
    run("codesign", "--verify", "--deep", "--strict", app)
    guide = stage / "How to install.txt"
    guide.write_text(
        "Drag Navak Desktop into Applications, then eject the disk image.\n\n"
        "This beta has an ad-hoc signature and no Apple notarization. Gatekeeper "
        "may block a downloaded copy. The source build instructions are in the "
        "Navak release documentation.\n", encoding="utf-8"
    )
    package = out / f"Navak-Desktop-{version}-macos-arm64-adhoc.dmg"
    dmgbuild.build_dmg(str(package), "Navak Desktop", settings={
        "format": "UDZO", "files": [str(app), str(guide)],
        "symlinks": {"Applications": "/Applications"},
        "background": str(ROOT / "assets/windows/installer.jpg"),
        "icon": str(resources / "Navak.icns"), "icon_size": 72, "text_size": 13,
        "window_rect": ((100, 100), (600, 400)),
        "icon_locations": {app.name: (135, 185), "Applications": (430, 185),
                           guide.name: (285, 315)},
    })
    return package


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument("binaries", type=Path)
    parser.add_argument("notices", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.version):
        parser.error("expected a release version X.Y.Z")
    builders = {"Darwin": macos, "Linux": debian}
    if platform.system() not in builders:
        parser.error("build on the native target OS")
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="navak-package-") as stage:
        print(builders[platform.system()](Path(stage), args.binaries.resolve(strict=True),
                                          args.notices.resolve(strict=True), args.output.resolve(),
                                          args.version))


if __name__ == "__main__":
    main()

"""Check the shipped Unix console and its foreground engine in a private home."""

import json
import plistlib
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time


def expect(value, expected, description):
    if value != expected:
        raise AssertionError(f"{description}: expected {expected!r}, got {value!r}")


def console(binary, home, *args, codes=(0,), timeout=10):
    result = subprocess.run(
        [binary, *args], env={"HOME": str(home)}, stdin=subprocess.DEVNULL,
        capture_output=True, text=True, timeout=timeout,
    )
    if result.returncode not in codes:
        raise RuntimeError(f"navak {' '.join(args)} exited {result.returncode}: {result.stderr}")
    return result


def stopped(cli, home):
    result = console(cli, home, "engine", "status", "--json", codes=(3,))
    expect(json.loads(result.stdout), {"running": False}, "stopped foreground status")


def verify_linux_background(cli, home, foreground_home, foreground_pid):
    import fcntl

    def running_pid(profile):
        return json.loads(console(cli, profile, "engine", "status", "--json").stdout)["status"]["pid"]

    console(cli, home, "engine", "start")
    try:
        pid = running_pid(home)
        console(cli, home, "engine", "start")
        expect(running_pid(home), pid, "repeated background start")
        # A separately installed helper takes a lock but never opens the socket.
        # Releasing the test's second lock lets it exit even on a broken build.
        probe = home.parent / "unready"
        probe.mkdir(mode=0o700)
        shutil.copy2(cli, probe / "navak")
        engine = probe / "navak-engine"
        engine.write_text(
            f"#!{sys.executable}\n"
            "import fcntl, os\n"
            "with open(os.path.join(os.environ['HOME'], 'started'), 'x') as marker:\n"
            "    fcntl.flock(marker, fcntl.LOCK_EX)\n"
            "    print('ready', file=marker, flush=True)\n"
            "    with open(os.path.join(os.environ['HOME'], 'lifetime')) as lifetime:\n"
            "        fcntl.flock(lifetime, fcntl.LOCK_SH)\n"
        )
        engine.chmod(0o700)
        with (probe / "lifetime").open("x") as lifetime:
            fcntl.flock(lifetime, fcntl.LOCK_EX)
            console(probe / "navak", probe, "engine", "start", codes=(1,), timeout=90)
            with (probe / "started").open() as marker:
                expect(marker.read(), "ready\n", "unready helper started")
                try:
                    fcntl.flock(marker, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError as error:
                    raise AssertionError("the failed start left its child running") from error
        expect(running_pid(home), pid, "background PID after unsuccessful startup")
    finally:
        console(cli, home, "engine", "stop")
    stopped(cli, home)
    console(cli, home, "engine", "stop")
    expect(running_pid(foreground_home), foreground_pid, "neighbor after background stops")


def verify(binaries, home):
    cli = binaries / "navak"
    engine = binaries / "navak-engine"
    argv = [str(engine), "--foreground"]
    if sys.platform == "darwin":
        socket = home / "Library/Application Support/Navak/data/run/engine.sock"
        plist = home / "Library/LaunchAgents/org.navak.engine.plist"
        expect(console(cli, home, "engine", "autostart", "on").stdout, "autostart on\n", "LaunchAgent installation")
        with plist.open("rb") as stream:
            entry = plistlib.load(stream)
        expect(entry["Label"], "org.navak.engine", "LaunchAgent label")
        expect(entry["LimitLoadToSessionType"], "Aqua", "LaunchAgent session")
        expect(entry["RunAtLoad"], True, "LaunchAgent RunAtLoad")
        expect(entry["ProgramArguments"], argv, "LaunchAgent argument vector")
        argv = entry["ProgramArguments"]
    else:
        socket = home / ".local/state/navak/run/engine.sock"
        argv = [str(cli), "engine", "start", "--foreground"]

    paths = console(cli, home, "paths").stdout.splitlines()
    expect([line for line in paths if line.startswith("socket: ")], [f"socket: {socket}"], "console socket path")
    expect(socket.exists(), False, "foreground socket outside its lifetime")
    stopped(cli, home)
    other = home.parent / "other-home"
    other.mkdir(mode=0o700)
    process = subprocess.Popen(argv, env={"HOME": str(home)}, stdin=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 10
        while process.poll() is None:
            result = console(cli, home, "engine", "status", "--json", codes=(0, 3))
            status = json.loads(result.stdout)
            if result.returncode == 0:
                expect(status["running"], True, "running foreground status")
                expect(status["status"]["pid"], process.pid, "foreground process ID")
                break
            expect(status, {"running": False}, "startup status")
            if time.monotonic() >= deadline:
                raise TimeoutError("the foreground engine did not start serving")
            time.sleep(0.05)
        else:
            raise RuntimeError(f"the foreground engine exited {process.returncode}")
        expect(socket.is_socket(), True, "Unix-domain socket")
        stopped(cli, other)
        if sys.platform == "linux":
            verify_linux_background(cli, other, home, process.pid)
        process.terminate()
        expect(process.wait(timeout=10), 0, "graceful engine exit")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=10)
    stopped(cli, home)
    expect(socket.exists(), False, "foreground socket outside its lifetime")
    if sys.platform == "darwin":
        expect(console(cli, home, "engine", "autostart", "off").stdout, "autostart off\n", "LaunchAgent removal")
        expect(plist.exists(), False, "removed LaunchAgent")
    print(f"PASS {sys.platform}: stopped, serving PID {process.pid}, stopped; "
          f"socket {socket.relative_to(home)}; separate home stopped")


def main():
    if sys.platform not in ("darwin", "linux") or len(sys.argv) != 2:
        raise SystemExit("usage on macOS or Linux: python3 verify-unix-foreground.py BIN_DIR")
    binaries = Path(sys.argv[1]).resolve(strict=True)
    # Keep the native macOS profile under Darwin's Unix-domain socket path limit.
    parent = "/private/tmp" if sys.platform == "darwin" else "/tmp"
    with tempfile.TemporaryDirectory(prefix="navak-", dir=parent) as root:
        home = Path(root) / "home"
        home.mkdir(mode=0o700)
        verify(binaries, home)


if __name__ == "__main__":
    main()

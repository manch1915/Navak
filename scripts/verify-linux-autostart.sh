#!/bin/sh
# Exercise the shipped autostart entry with the two Linux binaries from one build.
set -eu
umask 077

if [ "$#" -ne 1 ]; then
    echo "usage: sh scripts/verify-linux-autostart.sh PATH_TO_BINARY_DIRECTORY" >&2
    exit 2
fi
repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
bin=$(CDPATH= cd -- "$1" && pwd -P)
test -x "$bin/navak" && test -x "$bin/navak-engine"
fixture=$(mktemp -d /tmp/navak-autostart.XXXXXXXX)
engine="$fixture/bin/navak-engine"
pid=
start=

process_start() {
    awk '{print $22}' "/proc/$1/stat"
}

our_engine() {
    [ -n "$pid" ] && [ "$(readlink "/proc/$pid/exe")" = "$engine" ] &&
        [ -n "$start" ] && [ "$(process_start "$pid")" = "$start" ]
}

cleanup() {
    for exe in /proc/[0-9]*/exe; do
        [ "$(readlink "$exe" 2>/dev/null)" = "$engine" ] || continue
        pid=${exe#/proc/}
        pid=${pid%/exe}
        start=$(process_start "$pid" 2>/dev/null) || continue
        if our_engine; then kill -TERM "$pid" 2>/dev/null || true; fi
    done
    rm -rf -- "$fixture"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

mkdir -p "$fixture/bin" "$fixture/config/autostart" "$fixture/system/autostart" "$fixture/home" "$fixture/run"
cp "$bin/navak" "$bin/navak-engine" "$fixture/bin/"
entry="$fixture/config/autostart/navak-engine.desktop"
isolated() {
    env -i PATH="$fixture/bin:/usr/local/bin:/usr/bin:/bin" HOME="$fixture/home" \
        XDG_CONFIG_HOME="$fixture/config" XDG_CONFIG_DIRS="$fixture/system" \
        XDG_RUNTIME_DIR="$fixture/run" NAVAK_HOME="$fixture/home/navak" "$@"
}
stopped() {
    rc=0
    isolated navak engine status --json >"$fixture/status.json" || rc=$?
    [ "$rc" = 3 ] && python3 -c 'import json,sys; assert json.load(sys.stdin)["running"] is False' <"$fixture/status.json"
}
current_pid() {
    isolated navak engine status --json >"$fixture/status.json" || return 1
    python3 -c 'import json,sys; s=json.load(sys.stdin); assert s["running"] is True; print(s["status"]["pid"])' <"$fixture/status.json"
}
instance_count() {
    count=0
    for exe in /proc/[0-9]*/exe; do
        if [ "$(readlink "$exe" 2>/dev/null)" = "$engine" ]; then count=$((count+1)); fi
    done
    echo "$count"
}

stopped
install -m 600 "$repo/assets/linux/navak-engine.desktop" "$entry"
desktop-file-validate "$entry"
isolated dex --autostart
for attempt in $(seq 1 80); do
    if pid=$(current_pid); then break; fi
    sleep 0.1
done
test -n "$pid"
start=$(process_start "$pid")
our_engine
isolated dex --autostart
sleep 1
test "$(current_pid)" = "$pid"
our_engine
test "$(instance_count)" = 1
echo "Autostart launched one engine and preserved it on a second scan."

kill -TERM "$pid"
for attempt in $(seq 1 80); do
    if ! our_engine; then break; fi
    sleep 0.1
done
stopped
printf '\nHidden=true\n' >>"$entry"
desktop-file-validate "$entry"
isolated dex --autostart
sleep 1
stopped
test "$(instance_count)" = 0
echo "Disabling the entry kept the engine stopped."

# This script runs on the private bus created by the Rust test.
umask 077
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$GNOME_KEYRING_CONTROL"
owner_pid() {
    dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus \
        org.freedesktop.DBus.GetConnectionUnixProcessID string:org.freedesktop.secrets 2>/dev/null |
        awk '/uint32/ {print $2}'
}
owned=
stop_owned() {
    if [ -n "$owned" ] && [ "$(owner_pid)" = "$owned" ]; then
        kill -TERM "$owned"
    fi
}
trap 'stop_owned' EXIT
for phase in write reopen; do
    previous=$owned
    printf '%s' 'disposable-test-passphrase' | gnome-keyring-daemon \
        --unlock --components=secrets --control-directory="$GNOME_KEYRING_CONTROL" >/dev/null
    gnome-keyring-daemon --start --components=secrets --control-directory="$GNOME_KEYRING_CONTROL" >/dev/null
    owned=$(owner_pid)
    test -n "$owned"
    test "$owned" != "$previous"
    test "$(basename "$(readlink "/proc/$owned/exe")")" = gnome-keyring-daemon
    NAVAK_KEYRING_TEST_PHASE=$phase "$1" --exact "$2" --ignored --nocapture
    stop_owned
    attempts=0
    while [ "$(owner_pid)" = "$owned" ]; do
        attempts=$((attempts + 1))
        test "$attempts" -lt 100
        sleep 0.1
    done
done

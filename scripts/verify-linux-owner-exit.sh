#!/bin/sh
# Cargo runner for the manager-exit test on the disposable Ubuntu CI machine.
set -eu
umask 077

fake=$1
suite=$2
shift 2
stage=$(mktemp -d /tmp/navak-owner-exit.XXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
install -m 0555 -- "$suite" "$stage/suite"
install -d -m 0755 -- "$stage/examples"
install -m 0555 -- "$fake" "$stage/examples/fake_codex"
chmod 0755 "$stage"
cd -- "$stage"

# The fixture only sees its own PID namespace. Its unprivileged init reaps
# abandoned descendants, including when the test times out.
set -- /usr/bin/unshare --pid --fork --kill-child --mount-proc --net \
    /usr/bin/setpriv --reuid=65534 --regid=65534 --clear-groups --no-new-privs \
    /usr/bin/env -i PATH=/usr/bin:/bin HOME=/nonexistent \
    /usr/bin/tini -- /usr/bin/timeout -k 10s 5m "$stage/suite" "$@"
if [ "$(id -u)" != 0 ]; then set -- sudo -n "$@"; fi
if ! "$@" >"$stage/result" 2>&1
then
    cat "$stage/result" >&2
    exit 1
fi
cat "$stage/result"
# Rust's test harness also exits successfully when a filter matches nothing.
grep -Eq '^test result: ok\. 1 passed; 0 failed; ' "$stage/result"

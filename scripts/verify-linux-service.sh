#!/usr/bin/env bash
set -eu

fixture=$(mktemp -d)
trap 'rm -rf -- "$fixture"' EXIT
export HOME="$fixture/home"
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_RUNTIME_DIR="$fixture/run"
export SYSTEMD_UNIT_PATH="$XDG_CONFIG_HOME/systemd/user:/usr/lib/systemd/user"

install -d -m700 "$XDG_RUNTIME_DIR"
install -Dm755 /usr/bin/true "$HOME/.local/bin/navak-engine"
unit="$XDG_CONFIG_HOME/systemd/user/navak-engine.service"
install -Dm644 assets/linux/navak-engine.service "$unit"
systemd-analyze --user --generators=no --recursive-errors=no verify "$unit"

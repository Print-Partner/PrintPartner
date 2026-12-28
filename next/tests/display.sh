#!/usr/bin/env bash
# Run the graphical lifecycle with an isolated X server, D-Bus and unlocked test vault.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
: "${PP_BINARY:?supply the installed binary}"
private=$(mktemp -d)
trap 'rm -rf -- "$private"' EXIT
export HOME="$private" PP_TEST_PRIVATE_VAULT="$private" XDG_RUNTIME_DIR="$private/run" XAUTHORITY="$private/auth"
mkdir -p "$XDG_RUNTIME_DIR"
unset DBUS_SESSION_BUS_ADDRESS GNOME_KEYRING_CONTROL XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME WAYLAND_DISPLAY DISPLAY
dbus-run-session -- bash -euo pipefail <<'SESSION'
cookie=$(openssl rand -hex 16)
touch "$XAUTHORITY"
xauth -f "$XAUTHORITY" add :0 MIT-MAGIC-COOKIE-1 "$cookie"
Xvfb -nolisten tcp -auth "$XAUTHORITY" -displayfd 3 -screen 0 1440x960x24 3>"$HOME/display" &
xpid=$!
trap 'kill "$xpid" 2>/dev/null || true; wait "$xpid" || true' EXIT
for i in {1..100}; do [[ -s "$HOME/display" ]] && break; sleep 0.05; done
[[ -s "$HOME/display" ]]
export DISPLAY=":$(cat "$HOME/display")"
xauth -f "$XAUTHORITY" add "$DISPLAY" MIT-MAGIC-COOKIE-1 "$cookie"
openssl rand -hex 32 | tr -d '\n' | gnome-keyring-daemon --unlock --components=secrets >/dev/null
export PP_TEST_DISPLAY=1 PP_TEST_LIFECYCLE=1
timeout 100 node tests/desktop.cjs
SESSION

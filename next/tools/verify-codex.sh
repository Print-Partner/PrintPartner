#!/usr/bin/env bash
# Run the installed plugin in a separate network namespace and an empty Codex profile.
set -euo pipefail
umask 077
cd -- "$(dirname -- "$0")/.."
: "${PP_TEST_CODEX:?Set PP_TEST_CODEX to the built print-partner-local directory}"
export PP_TEST_CODEX="$(realpath "$PP_TEST_CODEX")"
export PP_BINARY="${PP_BINARY:-${CARGO_TARGET_DIR:-target}/release/printpartner-next}"
test -x "$PP_TEST_CODEX/plugins/print-partner/bin/pp-codex"
test -x "$PP_BINARY"
command -v codex >/dev/null
unset PP_NEXT_DATA PP_NEXT_ORIGIN PP_NEXT_PASSWORD_FILE PP_NEXT_LISTEN PP_NEXT_BROWSER PP_TEST_REMOTE PP_TEST_CONNECTED PP_TEST_TRAY PP_TEST_LIFECYCLE
bind=()
if [[ -n ${PP_EVIDENCE:-} ]]; then
    mkdir -p "$PP_EVIDENCE"
    export PP_EVIDENCE="$(realpath "$PP_EVIDENCE")"
    bind=(--bind "$PP_EVIDENCE" "$PP_EVIDENCE")
fi
exec bwrap --die-with-parent --unshare-net --ro-bind / / --tmpfs /run --tmpfs /tmp \
    --dev /dev --proc /proc --tmpfs /dev/shm --setenv HOME /tmp "${bind[@]}" -- node tests/desktop.cjs

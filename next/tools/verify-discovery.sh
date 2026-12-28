#!/bin/bash
# Simulate printer advertisements only on an isolated loopback network.
set -euo pipefail
cd "$(dirname "$0")/.."
export PP_BINARY=${PP_BINARY:-"${CARGO_TARGET_DIR:-target}/release/printpartner-next"}
test -x "$PP_BINARY"
export PP_OUTER_NET="$(readlink /proc/self/ns/net)"
exec bwrap --die-with-parent --unshare-user --unshare-net --dev-bind / / --cap-add CAP_NET_ADMIN -- bash -ec '
  test "$(readlink /proc/self/ns/net)" != "$PP_OUTER_NET"
  test "$(ip -o link show | wc -l)" = 1
  ip address add 192.168.4.29/24 dev lo
  ip address add 192.168.4.30/24 dev lo
  ip link set lo multicast on
  exec capsh --noamb -- -c "exec node tests/find-all.cjs"
'

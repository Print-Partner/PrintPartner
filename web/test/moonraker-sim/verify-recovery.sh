#!/usr/bin/env bash
# The workshop can reach only these in-process simulators.
set -euo pipefail
case "${1:-}" in
  '') scenario=recovery; modes=(--complete --failed) ;;
  --mixed) scenario=mixed; modes=(--accepted --lost) ;;
  *) echo 'Usage: verify-recovery.sh [--mixed]' >&2; exit 2 ;;
esac
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
if [[ -d "$here/source/tests" ]]; then
  next="$here/source"
  export PP_BINARY="${PP_BINARY:-$here/bin/printpartner-next}"
else
  next="$here/../../../next"
  : "${PP_BINARY:?Set PP_BINARY to the Print Partner Next executable}"
fi
PP_BINARY=$(realpath -e "$PP_BINARY")
export PP_BINARY
test -x "$PP_BINARY"
PP_OUTER_NET=$(readlink /proc/self/ns/net)
export PP_OUTER_NET
mounts=()
if [[ -n "${PP_EVIDENCE:-}" ]]; then
  mkdir -p "$PP_EVIDENCE"
  PP_EVIDENCE=$(mktemp -d "$PP_EVIDENCE/$scenario.XXXXXXXX")
  export PP_EVIDENCE
  printf 'Screenshots in %s\n' "$PP_EVIDENCE"
  mounts=(--bind "$PP_EVIDENCE" "$PP_EVIDENCE")
fi
cd "$next"
for mode in "${modes[@]}"; do
  bwrap --die-with-parent --unshare-net --ro-bind / / --tmpfs /tmp --tmpfs /run \
    --dev /dev --proc /proc --tmpfs /dev/shm --setenv HOME /tmp "${mounts[@]}" \
    -- node "$here/$scenario.cjs" "$mode"
done

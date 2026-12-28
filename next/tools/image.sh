#!/bin/bash
set -euo pipefail
# Run after cargo build --release --locked. No source or user directory in the context.
cd "$(dirname "$0")/.."
binary=${PP_BINARY:-"${CARGO_TARGET_DIR:-target}/release/printpartner-next"}
tag=${1:-printpartner-next:local}
test -x "$binary"
test "$(uname -s)" = Linux
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
root="$tmp/root"
install -Dm755 "$binary" "$root/printpartner-next"
install -Dm644 /etc/ssl/certs/ca-certificates.crt "$root/etc/ssl/certs/ca-certificates.crt"
ldd "$binary" > "$tmp/dependencies"
if grep -q 'not found' "$tmp/dependencies"; then exit 1; fi
awk '/=> \// {print $3} $1 ~ /^\// {print $1}' "$tmp/dependencies" | while read -r lib; do
    install -Dm755 "$lib" "$root$lib"
done
mkdir -p "$root/data" "$root/tmp"
chmod 1777 "$root/tmp"
docker build --network=none --pull=false --file Dockerfile --tag "$tag" "$tmp"

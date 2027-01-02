#!/usr/bin/env bash
# Run from Next with a locked toolchain and a populated Cargo cache.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
out=$(realpath "${1:?choose an empty directory for clean builds}")
test -d "$out" && test -z "$(ls -A "$out")" || { echo 'Use an empty directory.' >&2; exit 1; }
commit=$(git rev-parse HEAD)
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct "$commit")
export SOURCE_DATE_EPOCH
export CARGO_INCREMENTAL=0 TZ=UTC LC_ALL=C PP_RELEASE_CHANNEL=development
export CARGO_HOME=${CARGO_HOME:-"$HOME/.cargo"}
printf '%s\n' "$commit" > "$out/revision"
rustc -Vv > "$out/rustc"
cargo -V > "$out/cargo"
git -C .. archive "$commit:next" > "$out/source.tar"
for build in first second; do
    dir="$out/$build"
    mkdir -p "$dir/source"
    tar -xf "$out/source.tar" -C "$dir/source"
    (
        cd "$dir/source"
        export CARGO_TARGET_DIR="$dir/target"
        export RUSTFLAGS="--remap-path-prefix=$dir=/build --remap-path-prefix=$CARGO_HOME=/cargo"
        cargo build --locked --offline --release --bins
        "$CARGO_TARGET_DIR/release/printpartner-next" --identity > "$dir/identity.json"
        cd "$CARGO_TARGET_DIR/release"
        sha256sum printpartner-next pp-slicer pp-codex > "$dir/SHA256SUMS"
    )
done
for name in identity.json SHA256SUMS target/release/printpartner-next target/release/pp-slicer target/release/pp-codex; do
    cmp "$out/first/$name" "$out/second/$name"
done
cat "$out/first/SHA256SUMS"
echo "PASS two clean locked builds of $commit"

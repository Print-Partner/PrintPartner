#!/bin/sh
# Write Cargo's dependency inputs to a new tree without modifying the checkout.
# Usage: image-deps-tree.sh RUST_DIR OUTPUT_DIR
set -eu

mkdir -- "$2"
stubs=$(cd "$2" && pwd)
cd "$1"

find . -maxdepth 1 -name 'Cargo.*' -exec cp {} "$stubs" \;
[ ! -d .cargo ] || cp -R .cargo "$stubs"

for manifest in crates/*/Cargo.toml; do
  crate=${manifest%/Cargo.toml}
  mkdir -p "$stubs/$crate/src"
  cp "$manifest" "$stubs/$manifest"
  [ ! -f "$crate/src/lib.rs" ] || : > "$stubs/$crate/src/lib.rs"
  for main in "$crate/build.rs" "$crate/src/main.rs" "$crate"/src/bin/*.rs; do
    [ -f "$main" ] || continue
    mkdir -p "$stubs/${main%/*}"
    echo 'fn main() {}' > "$stubs/$main"
  done
  # Cargo rejects a manifest whose [[test]] has no file. Undeclared tests need no stub.
  awk '/^\[/ { test = ($0 == "[[test]]") } test && $1 == "name" { gsub(/"/, "", $3); print $3 }' "$manifest" |
    while read -r name; do
      case "$name" in
        ''|*[!a-zA-Z0-9_-]*) echo "Unsupported test name in $manifest" >&2; exit 1 ;;
      esac
      mkdir -p "$stubs/$crate/tests"
      : > "$stubs/$crate/tests/$name.rs"
    done
done

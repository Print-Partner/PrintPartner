#!/bin/sh
# Reduce a copy of rust/ to what Cargo needs to compile the dependencies.
#
#   image-deps-tree.sh RUST_DIR
#
# Dockerfile.rust runs it on a throwaway copy. Manifests, the lockfile and Cargo
# config stay. Each target Cargo looks for becomes an empty stub, so the result, and
# the image layer built from it, changes only when a manifest, the lockfile or a
# target's name does.
set -eu

cd "$1"
stubs=$(mktemp -d)
trap 'rm -r "$stubs"' EXIT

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
      mkdir -p "$stubs/$crate/tests"
      : > "$stubs/$crate/tests/$name.rs"
    done
done

find . -mindepth 1 -maxdepth 1 -exec rm -rf {} +
cp -R "$stubs/." .

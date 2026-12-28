#!/usr/bin/env bash
# Exercise every installed payload without changing the machine's package database.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
source_bin=$(realpath "${PP_BINARY:?supply the source executable}")
packages=$(realpath "${1:?supply the directory created by linux.sh}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
for kind in app deb rpm arch; do mkdir "$scratch/$kind"; done
(
    cd "$packages"
    sha256sum -c SHA256SUMS
    openssl genpkey -algorithm Ed25519 -out "$scratch/ephemeral.pem"
    openssl pkey -in "$scratch/ephemeral.pem" -pubout -out "$scratch/test.pub"
    for package in *.rpm *.deb *.pkg.tar.zst *.AppImage SHA256SUMS; do
        openssl pkeyutl -sign -inkey "$scratch/ephemeral.pem" -rawin -in "$package" -out "$scratch/test.sig"
        openssl pkeyutl -verify -pubin -inkey "$scratch/test.pub" -rawin -in "$package" -sigfile "$scratch/test.sig"
    done
    dpkg-deb --extract ./*.deb "$scratch/deb"
    rpm2cpio ./*.rpm | bsdtar -xf - -C "$scratch/rpm"
    bsdtar -xf ./*.pkg.tar.zst -C "$scratch/arch"
)
(
    cd "$scratch/app"
    images=("$packages"/*.AppImage)
    test "${#images[@]}" = 1
    "${images[0]}" --appimage-extract >/dev/null
    test -x squashfs-root/AppRun
)
for root in "$scratch"/{app/squashfs-root,deb,rpm,arch}; do
    program="$root/usr/bin/printpartner-next"
    cmp "$program" "$source_bin"
    test -x "$program"
    desktop-file-validate "$root/usr/share/applications/com.poitee.printpartner.next.desktop"
    test -z "$(find "$root" -type f \( -iname '*.node' -o -iname 'node' -o -iname '*webdriver*' -o -iname '*automation*' \) -print -quit)"
    "$program" --identity
    PP_BINARY="$program" PP_TEST_LIFECYCLE=1 node tests/desktop.cjs
done
PP_BINARY="$scratch/deb/usr/bin/printpartner-next" PP_NO_WEBGL=1 node tests/objects.cjs
echo 'PASS four Linux package payloads, disposable signatures, native launches and software rendering'

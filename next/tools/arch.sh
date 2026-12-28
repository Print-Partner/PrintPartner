#!/bin/bash
# Package the tested binary in a private build directory. No installation steps.
set -euo pipefail
binary=$(realpath "${1:?supply the tested Linux binary}")
dest=$(realpath "${2:?supply an existing output directory}")
project=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
license=$project/../LICENSE
test -f "$license"
test -d "$dest"
version=$("$binary" --identity | python3 -c '
import json, sys, re
meta=json.load(sys.stdin)
assert (meta["platform"],meta["architecture"],meta["channel"])==("linux","x86_64","development")
assert re.fullmatch(r"desktop-v[0-9]+\.[0-9]+\.[0-9]+-dev", meta["tag"])
print(meta["tag"].removeprefix("desktop-v").replace("-dev", ".dev"))')
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
cd "$stage"
install -m755 "$binary" printpartner-next
install -m644 "$license" LICENSE
install -m644 "$project/tools/com.poitee.printpartner.next.desktop" .
desktop-file-validate com.poitee.printpartner.next.desktop
sha=$(sha256sum printpartner-next LICENSE com.poitee.printpartner.next.desktop | cut -c1-64)
printf 'pkgver=%s\nsha256sums=(%s)\n' "$version" "$sha" > PKGBUILD
cat >>PKGBUILD <<'EOF'
pkgname=printpartner-next-dev
pkgrel=1
pkgdesc='Print Partner Next local kit workshop by Chad Lynch, Rust development build'
arch=('x86_64')
license=('CC-BY-NC-4.0')
depends=('glibc' 'gcc-libs' 'ca-certificates')
optdepends=('chromium: desktop window when no other Chromium browser is installed'
            'libsecret: desktop credentials with Secret Service'
            'glib2: open folders and external browser windows')
options=('!strip' '!debug')
source=('printpartner-next' 'LICENSE' 'com.poitee.printpartner.next.desktop')
package() {
  install -Dm755 printpartner-next "$pkgdir/usr/bin/printpartner-next"
  install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
  install -Dm644 com.poitee.printpartner.next.desktop -t "$pkgdir/usr/share/applications"
}
EOF
# makepkg records both absolute directories. Use the same private build
# paths for each reproducibility run without leaving a shared directory.
if command -v bwrap >/dev/null; then
  bwrap --die-with-parent --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp \
    --bind "$stage" /tmp/printpartner-build --bind "$dest" /tmp/printpartner-out \
    --chdir /tmp/printpartner-build -- env PKGDEST=/tmp/printpartner-out PKGEXT=.pkg.tar.zst \
    makepkg --nodeps --nosign --noconfirm
else
  PKGDEST="$dest" PKGEXT=.pkg.tar.zst makepkg --nodeps --nosign --noconfirm
fi

#!/usr/bin/env bash
# Build per-user AppImage and system packages without installing anything.
set -euo pipefail
umask 022
binary=$(realpath "${1:?supply the tested binary}")
dest=$(realpath "${2:?supply a new, empty output directory}")
runtime=$(realpath "${3:?supply the pinned AppImage runtime}")
tools=$(cd -- "$(dirname -- "$0")" && pwd -P)
test -d "$dest" && test -z "$(ls -A "$dest")" || { echo 'Use an empty output directory.' >&2; exit 1; }
printf '%s  %s\n' 617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46 "$runtime" | sha256sum -c -
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:?supply the source commit epoch}
version=$("$binary" --identity | python3 -c '
import json,re,sys
m=json.load(sys.stdin)
if (m["platform"],m["architecture"],m["channel"])!=("linux","x86_64","development") or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+",m["version"]):
    sys.exit("Expected a native x86-64 Linux development build")
print(m["version"])')
glibc=$(readelf --version-info "$binary" | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' | cut -d_ -f2 | sort -Vu | tail -1)
test -n "$glibc"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
name=printpartner-next-dev
desktop=com.poitee.printpartner.next.desktop
base="$stage/root"
install -Dm755 "$binary" "$base/usr/bin/printpartner-next"
install -Dm644 "$tools/../../LICENSE" "$base/usr/share/licenses/$name/LICENSE"
install -Dm644 "$tools/$desktop" -t "$base/usr/share/applications"
desktop-file-validate "$base/usr/share/applications/$desktop"
mkdir -p "$stage/deb/DEBIAN"
cp -a "$base/usr" "$stage/deb/"
cat > "$stage/deb/DEBIAN/control" <<EOF
Package: $name
Version: $version~dev-1
Architecture: amd64
Maintainer: Print Partner <noreply@users.noreply.github.com>
Section: graphics
Priority: optional
Depends: libc6 (>= $glibc), libgcc-s1, ca-certificates
Recommends: chromium | chromium-browser | google-chrome-stable, libsecret-tools
Description: Print Partner Next development build for layered kit planning
EOF
dpkg-deb --root-owner-group -Zxz --build "$stage/deb" "$dest/${name}_${version}~dev-1_amd64.deb"
cat > "$stage/workshop.spec" <<EOF
Name: $name
Version: $version
Release: 0.dev1
Summary: Print Partner Next development build for layered kit planning
License: CC-BY-NC-4.0
Requires: glibc >= $glibc, libgcc, ca-certificates
Recommends: chromium, libsecret
%global debug_package %{nil}
%global __os_install_post %{nil}
%description
Plan layered kits and track individual printed parts.
%install
cp -a "$base/usr" "%{buildroot}/"
%files
/usr/bin/printpartner-next
/usr/share/applications/$desktop
%license /usr/share/licenses/$name/LICENSE
EOF
rpmbuild --define "_dbpath $stage/rpmdb" --define "_topdir $stage/rpm" --define "_buildhost localhost" \
  --define "use_source_date_epoch_as_buildtime 1" --define "build_mtime_policy clamp_to_source_date_epoch" \
  -bb "$stage/workshop.spec"
cp "$stage"/rpm/RPMS/x86_64/*.rpm "$dest/"
app="$dest/PrintPartner-$version-dev-x86_64.AppImage"
cat > "$base/AppRun" <<'EOF'
#!/bin/sh
set -eu
umask 077
cd -- "$(dirname -- "$0")"
exec ./usr/bin/printpartner-next --desktop "$@"
EOF
chmod 755 "$base/AppRun"
cat > "$base/printer.svg" <<'EOF'
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 96 96">
<rect width="96" height="96" rx="20" fill="#152529"/>
<path fill="#7be0c0" d="M48 14 84 33 48 52 12 33zM12 43 48 62 84 43V54L48 73 12 54zm0 21L48 83 84 64v9L48 92 12 73z"/>
</svg>
EOF
ln -s printer.svg "$base/.DirIcon"
sed -e 's|^Exec=.*|Exec=AppRun|' -e '/^TryExec=/d' "$tools/$desktop" > "$base/$desktop"
desktop-file-validate "$base/$desktop"
mksquashfs "$base" "$stage/body" -noappend -comp zstd -all-root -processors 2 -no-progress
cat "$runtime" "$stage/body" > "$app"
chmod 755 "$app"
bash "$tools/arch.sh" "$binary" "$dest"
(cd "$dest" && sha256sum -- *.AppImage *.deb *.rpm *.pkg.tar.zst > SHA256SUMS)

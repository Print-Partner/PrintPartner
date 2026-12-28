#!/usr/bin/env bash
# Use the native Mac for the requested architecture. Only --sign submits anything.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
binary=${1:?supply the native binary}
out=${2:?supply an empty output directory}
mode=${3:---unsigned}
test "$(uname -s)" = Darwin || { echo 'A native Mac is required.' >&2; exit 1; }
test -d "$out" && test -z "$(ls -A "$out")" || { echo 'Choose an empty directory.' >&2; exit 1; }
commit=${GITHUB_SHA:-$(git rev-parse HEAD)}
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
app="$tmp/image/Print Partner.app"
mkdir "$tmp/image"
python3 -B tools/release.py build "$binary" "$tmp/native.zip" --commit "$commit" > "$tmp/meta"
unzip -q "$tmp/native.zip" 'Print Partner.app/*' -d "$tmp/image"
arch=$(uname -m)
test "$(lipo -archs "$app/Contents/MacOS/Print Partner")" = "$arch"
tag=$("$binary" --identity | python3 -c 'import json,sys;print(json.load(sys.stdin)["tag"])')
name="PrintPartner-$tag-macos-${arch/arm64/aarch64}"
case "$mode" in
    --unsigned)
        [[ "$tag" = *-dev ]] || { echo 'Only development builds may use --unsigned.' >&2; exit 1; }
        cp "$tmp/native.zip" "$out/$name.zip"
        cp "$tmp/meta" "$out/release.json"
        ;;
    --sign)
        : "${PP_DEVELOPER_ID:?Set the local Developer ID identity name}"
        : "${PP_NOTARY_PROFILE:?Provide the name of a local notarytool keychain profile}"
        [[ "$tag" != *-dev ]] || { echo 'Choose a stable or beta build.' >&2; exit 1; }
        codesign --force --timestamp --options runtime --sign "$PP_DEVELOPER_ID" "$app"
        codesign --verify --deep --strict "$app"
        ditto -c -k --keepParent "$app" "$tmp/notarize.zip"
        xcrun notarytool submit "$tmp/notarize.zip" --keychain-profile "$PP_NOTARY_PROFILE" --wait
        xcrun stapler staple "$app"
        xcrun stapler validate "$app"
        python3 -B tools/release.py build "$app" "$out/$name.zip" --commit "$commit" > "$out/release.json"
        unzip -q "$out/$name.zip" -d "$tmp/reopen"
        codesign --verify --deep --strict "$tmp/reopen/Print Partner.app"
        spctl --assess --type execute "$tmp/reopen/Print Partner.app"
        ;;
    *) echo 'Select --unsigned or --sign.' >&2; exit 2 ;;
esac
ln -s /Applications "$tmp/image/Applications"
disk="$out/$name.dmg"
hdiutil create -quiet -volname 'Print Partner' -srcfolder "$tmp/image" -format UDZO "$disk"
if [[ "$mode" = --sign ]]; then
    codesign --timestamp --sign "$PP_DEVELOPER_ID" "$disk"
    xcrun notarytool submit "$disk" --keychain-profile "$PP_NOTARY_PROFILE" --wait
    xcrun stapler staple "$disk"
    xcrun stapler validate "$disk"
    spctl --assess --type open --context context:primary-signature "$disk"
fi
hdiutil verify "$disk"
(cd "$out" && shasum -a 256 -- *.dmg *.zip release.json > SHA256SUMS)

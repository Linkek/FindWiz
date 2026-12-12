#!/usr/bin/env bash
set -euo pipefail

version=$1
platform=$2
binaries=$(cd -- "$3" && pwd)
notices=$(cd -- "$4" && pwd)
mkdir -p "$5"
output=$(cd -- "$5" && pwd)
repo=$(cd -- "$(dirname -- "$0")/../.." && pwd)
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT

app="$stage/FindWiz.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 755 "$binaries/findwiz" "$binaries/findwiz-cli" "$binaries/fwz" "$contents/MacOS/"
install -m 644 "$repo/assets/findwiz.icns" "$contents/Resources/FindWiz.icns"
install -m 644 "$repo/LICENSE" "$notices/THIRD-PARTY-NOTICES.txt" "$notices/COPYRIGHT-library.html" "$contents/Resources/"

python3 - "$contents/Info.plist" "$version" <<'PY'
import plistlib
import sys

with open(sys.argv[1], "wb") as file:
    plistlib.dump({
        "CFBundleName": "FindWiz",
        "CFBundleDisplayName": "FindWiz",
        "CFBundleExecutable": "findwiz",
        "CFBundleIconFile": "FindWiz.icns",
        "CFBundleIdentifier": "io.github.linkek.findwiz",
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": sys.argv[2],
        "CFBundleVersion": sys.argv[2],
        "LSMinimumSystemVersion": "12.0",
        "NSHighResolutionCapable": True,
    }, file)
PY

plutil -lint "$contents/Info.plist"
codesign --force --sign - --timestamp=none "$contents/MacOS/findwiz-cli"
codesign --force --sign - --timestamp=none "$contents/MacOS/fwz"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --deep --strict "$app"
tar -czf "$output/findwiz-macos-$platform.tar.gz" -C "$stage" FindWiz.app
ln -s /Applications "$stage/Applications"

hdiutil create -ov -volname FindWiz -srcfolder "$stage" -fs HFS+ -format UDZO \
    "$output/findwiz-macos-$platform.dmg"

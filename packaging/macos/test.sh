#!/usr/bin/env bash
set -euo pipefail

version=$1
platform=$2
output=$(cd -- "$3" && pwd)
repo=$(cd -- "$(dirname -- "$0")/../.." && pwd)
stage=$(mktemp -d)
cleanup() {
    if [[ -d "$stage/mount/FindWiz.app" ]]; then
        hdiutil detach "$stage/mount"
    fi
    rm -rf -- "$stage"
}
trap cleanup EXIT

mkdir "$stage/mount"
hdiutil attach -nobrowse -readonly -mountpoint "$stage/mount" "$output/findwiz-macos-$platform.dmg"
app="$stage/mount/FindWiz.app"
[[ "$(readlink "$stage/mount/Applications")" == /Applications ]]
[[ "$(lipo -archs "$app/Contents/MacOS/findwiz")" == "$(uname -m)" ]]
codesign --verify --deep --strict "$app"
python3 "$repo/packaging/test-cli.py" "$app/Contents/MacOS/findwiz-cli" "$version"
FINDWIZ_STATE_DIR="$stage/state" swift "$repo/packaging/macos/test-desktop.swift" "$app" "$version"

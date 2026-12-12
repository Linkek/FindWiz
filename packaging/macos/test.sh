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

mkdir "$stage/archive"
tar -xzf "$output/findwiz-macos-$platform.tar.gz" -C "$stage/archive"
codesign --verify --deep --strict "$stage/archive/FindWiz.app"
python3 "$repo/packaging/test-cli.py" "$stage/archive/FindWiz.app/Contents/MacOS/findwiz-cli" "$version"
python3 "$repo/packaging/test-cli.py" "$stage/archive/FindWiz.app/Contents/MacOS/fwz" "$version"

mkdir "$stage/mount"
hdiutil attach -nobrowse -readonly -mountpoint "$stage/mount" "$output/findwiz-macos-$platform.dmg"
app="$stage/mount/FindWiz.app"
[[ "$(readlink "$stage/mount/Applications")" == /Applications ]]
[[ "$(lipo -archs "$app/Contents/MacOS/findwiz")" == "$(uname -m)" ]]
codesign --verify --deep --strict "$app"
python3 "$repo/packaging/test-cli.py" "$app/Contents/MacOS/findwiz-cli" "$version"
python3 "$repo/packaging/test-cli.py" "$app/Contents/MacOS/fwz" "$version"

mkdir "$stage/home"
startup() {
    env -u FINDWIZ_STATE_DIR HOME="$stage/home" CFFIXED_USER_HOME="$stage/home" \
        "$app/Contents/MacOS/findwiz-cli" --json startup "$1"
}
agent="$stage/home/Library/LaunchAgents/io.github.linkek.findwiz.plist"
startup status | jq -e '.enabled == false' >/dev/null
startup enable | jq -e '.enabled == true' >/dev/null
startup status | jq -e '.enabled == true' >/dev/null
plutil -lint "$agent"
[[ "$(plutil -extract Label raw -o - "$agent")" == io.github.linkek.findwiz ]]
program=$(plutil -extract ProgramArguments.0 raw -o - "$agent")
[[ "$program" -ef "$app/Contents/MacOS/findwiz" ]]
[[ "$(plutil -extract ProgramArguments.1 raw -o - "$agent")" == --background ]]
[[ "$(plutil -extract RunAtLoad raw -o - "$agent")" == true ]]
startup disable | jq -e '.enabled == false' >/dev/null
startup status | jq -e '.enabled == false' >/dev/null
[[ ! -e "$agent" ]]
printf 'Verified bundled CLI registration and removal of the disposable FindWiz launch agent.\n'

FINDWIZ_STATE_DIR="$stage/state" swift "$repo/packaging/macos/test-desktop.swift" "$app" "$version"

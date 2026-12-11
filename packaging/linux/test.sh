#!/usr/bin/env bash
set -euo pipefail

version=$1
output=$(realpath "$2")
repo=$(cd -- "$(dirname -- "$0")/../.." && pwd)
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT

mkdir "$stage/archive" "$stage/home"
mkdir -m 700 "$stage/runtime"
tar -xzf "$output/findwiz-linux-x64.tar.gz" -C "$stage/archive"
python3 "$repo/packaging/test-cli.py" "$stage/archive/findwiz-cli" "$version"

deb="$output/findwiz-linux-x64.deb"
[[ "$(dpkg-deb -f "$deb" Architecture)" == amd64 ]]
[[ "$(dpkg-deb -f "$deb" Version)" == "$version" ]]
sudo apt-get install -y "$deb"
desktop-file-validate /usr/share/applications/io.github.linkek.findwiz.desktop
python3 "$repo/packaging/test-cli.py" /usr/bin/findwiz-cli "$version"
[[ "$(/usr/bin/findwiz-provider --version)" == "findwiz-provider $version" ]]

for desktop in "$stage/archive/findwiz" /usr/bin/findwiz; do
    env -u WAYLAND_DISPLAY HOME="$stage/home" FINDWIZ_STATE_DIR="$stage/state" \
        XDG_RUNTIME_DIR="$stage/runtime" LIBGL_ALWAYS_SOFTWARE=1 \
        xvfb-run -a bash -se -- "$desktop" <<'SMOKE'
"$1" &
app=$!
trap 'kill "$app" 2>/dev/null || true; wait "$app" 2>/dev/null || true' EXIT
for ((attempt = 0; attempt < 120; attempt++)); do
    kill -0 "$app"
    title="$(xdotool search --onlyvisible --pid "$app" --name '^FindWiz$' getwindowname 2>/dev/null || true)"
    if [[ "$title" == FindWiz ]]; then
        printf '%s opened its FindWiz window.\n' "$1"
        exit 0
    fi
    sleep 0.25
done
echo "Timed out waiting for the FindWiz window from $1." >&2
exit 1
SMOKE
done

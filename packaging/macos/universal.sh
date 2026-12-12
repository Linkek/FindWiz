#!/usr/bin/env bash
set -euo pipefail

product=findwiz
app_name=FindWiz
cli=findwiz-cli
shortcut=fwz

if [[ $# != 1 ]]; then
    printf 'Usage: %s <directory containing macOS DMGs>\n' "$0" >&2
    exit 2
fi
output=$(cd -- "$1" && pwd)
repo=$(cd -- "$(dirname -- "$0")/../.." && pwd)
stage=$(mktemp -d "$output/.${product}-universal.XXXXXX")
intel="$stage/intel"
apple="$stage/apple"
verified="$stage/verified"
payload="$stage/payload"
mkdir "$intel" "$apple" "$verified" "$payload"

mounted=()
cleanup() {
    local status=$? mount cleanup_failed=0
    for mount in "${mounted[@]:-}"; do
        [[ -n "$mount" ]] || continue
        hdiutil detach "$mount" || hdiutil detach -force "$mount" || cleanup_failed=1
    done
    if [[ "$cleanup_failed" == 0 ]]; then
        rm -rf -- "$stage"
    fi
    if [[ "$status" == 0 && "$cleanup_failed" != 0 ]]; then
        exit 1
    fi
}
trap cleanup EXIT

attach() {
    hdiutil attach -nobrowse -readonly -mountpoint "$1" "$2"
    mounted+=("$1")
}

attach "$intel" "$output/${product}-macos-intel.dmg"
attach "$apple" "$output/${product}-macos-apple-silicon.dmg"

bundle="$app_name.app"
intel_contents="$intel/$bundle/Contents"
apple_contents="$apple/$bundle/Contents"
cmp "$intel_contents/Info.plist" "$apple_contents/Info.plist"
version=$(plutil -extract CFBundleShortVersionString raw -o - "$apple_contents/Info.plist")
[[ "$(plutil -extract CFBundleExecutable raw -o - "$apple_contents/Info.plist")" == "$product" ]]
cmp "$intel_contents/Resources/$app_name.icns" "$apple_contents/Resources/$app_name.icns"

app="$payload/$bundle"
ditto "$apple/$bundle" "$app"
for binary in "$product" "$cli" "$shortcut"; do
    [[ "$(lipo -archs "$intel_contents/MacOS/$binary")" == x86_64 ]]
    [[ "$(lipo -archs "$apple_contents/MacOS/$binary")" == arm64 ]]
    lipo -create "$intel_contents/MacOS/$binary" "$apple_contents/MacOS/$binary" \
        -output "$stage/$binary"
    chmod 755 "$stage/$binary"
    mv -f "$stage/$binary" "$app/Contents/MacOS/$binary"
done

intel_resources="$intel_contents/Resources"
apple_resources="$apple_contents/Resources"
resources="$app/Contents/Resources"
for notice in LICENSE THIRD-PARTY-NOTICES.txt COPYRIGHT-library.html; do
    [[ -s "$intel_resources/$notice" && -s "$apple_resources/$notice" ]]
done
cmp "$intel_resources/LICENSE" "$apple_resources/LICENSE"

# Both Cargo target graphs contribute to the universal application.
{
    printf '%s third-party notices for macOS\n\n=== Intel (x86_64) ===\n\n' "$app_name"
    cat "$intel_resources/THIRD-PARTY-NOTICES.txt"
    printf '\n\n=== Apple Silicon (arm64) ===\n\n'
    cat "$apple_resources/THIRD-PARTY-NOTICES.txt"
} > "$resources/THIRD-PARTY-NOTICES.txt"

if ! cmp -s "$intel_resources/COPYRIGHT-library.html" "$apple_resources/COPYRIGHT-library.html"; then
    cp "$intel_resources/COPYRIGHT-library.html" "$resources/COPYRIGHT-library-intel.html"
    cp "$apple_resources/COPYRIGHT-library.html" "$resources/COPYRIGHT-library-apple-silicon.html"
    cat > "$resources/COPYRIGHT-library.html" <<'HTML'
<!doctype html>
<html lang="en">
<meta charset="utf-8">
<title>Rust Standard Library attributions</title>
<h1>Rust Standard Library attributions</h1>
<ul>
<li><a href="COPYRIGHT-library-intel.html">Intel (x86_64)</a></li>
<li><a href="COPYRIGHT-library-apple-silicon.html">Apple Silicon (arm64)</a></li>
</ul>
</html>
HTML
fi

codesign --force --sign - --timestamp=none "$app/Contents/MacOS/$cli"
codesign --force --sign - --timestamp=none "$app/Contents/MacOS/$shortcut"
codesign --force --sign - --timestamp=none "$app"
ln -s /Applications "$payload/Applications"

image="${product}-macos-universal.dmg"
hdiutil create -volname "$app_name" -srcfolder "$payload" -fs HFS+ -format UDZO "$stage/$image"
hdiutil verify "$stage/$image"
attach "$verified" "$stage/$image"

mounted_app="$verified/$bundle"
[[ "$(readlink "$verified/Applications")" == /Applications ]]
cmp "$app/Contents/Info.plist" "$mounted_app/Contents/Info.plist"
diff -qr "$resources" "$mounted_app/Contents/Resources"
for binary in "$product" "$cli" "$shortcut"; do
    lipo "$mounted_app/Contents/MacOS/$binary" -verify_arch x86_64 arm64
done
cli_path="$mounted_app/Contents/MacOS/$cli"
codesign --verify --all-architectures --deep --strict "$mounted_app"
codesign --verify --all-architectures --strict "$cli_path"
[[ "$("$cli_path" --version)" == "$cli $version" ]]
python3 "$repo/packaging/test-cli.py" "$cli_path" "$version"
codesign --verify --all-architectures --strict "$mounted_app/Contents/MacOS/$shortcut"
python3 "$repo/packaging/test-cli.py" "$mounted_app/Contents/MacOS/$shortcut" "$version"
if [[ "$(uname -m)" == arm64 ]] && arch -x86_64 /usr/bin/true 2>/dev/null; then
    [[ "$(arch -x86_64 "$cli_path" --version)" == "$cli $version" ]]
fi

# Detach the images before publishing the verified result.
hdiutil detach "$verified"
mounted=("$intel" "$apple")
hdiutil detach "$apple"
mounted=("$intel")
hdiutil detach "$intel"
mounted=()
mv -f "$stage/$image" "$output/$image"
printf 'Verified %s for Apple Silicon and Intel.\n' "$output/$image"

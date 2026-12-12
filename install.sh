#!/bin/sh
set -eu

fail() {
    printf 'FindWiz install: %s\n' "$*" >&2
    exit 1
}

base=https://github.com/Linkek/FindWiz/releases
source=$base/latest/download
case "$#" in
    0) ;;
    2)
        [ "$1" = --version ] || fail 'Usage: sh install.sh [--version v0.1.0]'
        printf '%s\n' "$2" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' ||
            fail 'Use a release tag such as v0.1.0.'
        source=$base/download/$2
        ;;
    *) fail 'Usage: sh install.sh [--version v0.1.0]' ;;
esac

case "$(uname -s):$(uname -m)" in
    Linux:x86_64) asset=findwiz-linux-x64.tar.gz ;;
    Darwin:arm64) asset=findwiz-macos-apple-silicon.dmg ;;
    Darwin:x86_64)
        if [ "$(sysctl -in sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
            asset=findwiz-macos-apple-silicon.dmg
        else
            asset=findwiz-macos-intel.dmg
        fi
        ;;
    *) fail 'Supported platforms are Linux x64 and macOS Intel or Apple Silicon.' ;;
esac

scratch=$(mktemp -d)
install_work=
install_lock=
app=
mounted=
cleanup() {
    if [ -n "$mounted" ]; then hdiutil detach "$mounted" -quiet || true; fi
    if [ -n "$install_work" ]; then
        if [ -e "$install_work/previous.app" ] && [ ! -e "$app" ]; then
            mv -- "$install_work/previous.app" "$app" ||
                printf 'Previous FindWiz app retained at %s/previous.app.\n' "$install_work" >&2
        fi
        if [ ! -e "$install_work/previous.app" ] || [ -e "$app" ]; then
            rm -rf -- "$install_work"
        fi
    fi
    if [ -n "$install_lock" ]; then rmdir "$install_lock"; fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

download() {
    curl --proto '=https' --proto-redir '=https' --retry 3 -fLsS "$source/$1" -o "$scratch/$1"
}
download SHA256SUMS
download "$asset"
expected=$(awk -v asset="$asset" '$2 == asset || $2 == "*" asset { print tolower($1) }' "$scratch/SHA256SUMS")
if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$scratch/$asset")
else
    actual=$(shasum -a 256 "$scratch/$asset")
fi
[ "$expected" = "${actual%% *}" ] || fail 'The downloaded package failed SHA-256 verification.'

bin=$HOME/.local/bin
install -d "$bin"
case "$asset" in
    *.tar.gz)
        data=${XDG_DATA_HOME:-"$HOME/.local/share"}
        case "$data" in /*) ;; *) data="$HOME/.local/share" ;; esac
        desktop=io.github.linkek.findwiz
        tar -xzf "$scratch/$asset" -C "$scratch"
        install -m 755 "$scratch/findwiz" "$scratch/findwiz-cli" "$bin/"
        # Releases before the fwz shortcut ship only findwiz-cli.
        if [ -f "$scratch/fwz" ] && [ ! -L "$scratch/fwz" ]; then install -m 755 "$scratch/fwz" "$bin/"; fi
        install -d "$data/applications" "$data/icons/hicolor/scalable/apps" "$data/doc/findwiz"
        install -m 644 "$scratch/share/icons/hicolor/scalable/apps/$desktop.svg" "$data/icons/hicolor/scalable/apps/"
        install -m 644 "$scratch/LICENSE" "$scratch/THIRD-PARTY-NOTICES.txt" "$scratch/COPYRIGHT-library.html" "$data/doc/findwiz/"
        executable=$(printf '%s\n' "$bin/findwiz" |
            sed 's/\\/\\\\/g; s/["$`]/\\&/g; s/\\/\\\\/g; s/%/%%/g')
        while IFS= read -r line; do
            case "$line" in
                Exec=*) printf 'Exec="%s"\n' "$executable" ;;
                *) printf '%s\n' "$line" ;;
            esac
        done < "$scratch/share/applications/$desktop.desktop" > "$scratch/launcher.desktop"
        install -m 644 "$scratch/launcher.desktop" "$data/applications/$desktop.desktop"
        printf 'FindWiz is available from the application menu or at %s/findwiz.\n' "$bin"
        ;;
    *.dmg)
        mkdir "$scratch/mount"
        hdiutil attach -nobrowse -readonly -mountpoint "$scratch/mount" "$scratch/$asset" >/dev/null
        mounted=$scratch/mount
        applications=$HOME/Applications
        app=$applications/FindWiz.app
        install -d "$applications"
        mkdir "$applications/.findwiz-install.lock" || fail "An installation is active in $applications."
        install_lock=$applications/.findwiz-install.lock
        if [ -e "$app" ]; then
            existing_id=$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$app/Contents/Info.plist" 2>/dev/null || true)
            [ "$existing_id" = io.github.linkek.findwiz ] || fail "An unrelated application already exists at $app."
        fi
        cli=$bin/findwiz-cli
        cli_target=$app/Contents/MacOS/findwiz-cli
        if [ -e "$cli" ] || [ -L "$cli" ]; then
            [ "$(readlink "$cli" || true)" = "$cli_target" ] || fail "An unrelated command already exists at $cli."
        fi
        shortcut=$bin/fwz
        shortcut_target=$app/Contents/MacOS/fwz
        if [ -e "$shortcut" ] || [ -L "$shortcut" ]; then
            [ "$(readlink "$shortcut" || true)" = "$shortcut_target" ] || fail "An unrelated command already exists at $shortcut."
        fi
        install_work=$(mktemp -d "$applications/.findwiz.XXXXXXXX")
        ditto "$mounted/FindWiz.app" "$install_work/FindWiz.app"
        codesign --verify --deep --strict "$install_work/FindWiz.app"
        if [ -e "$app" ]; then mv -- "$app" "$install_work/previous.app"; fi
        mv -- "$install_work/FindWiz.app" "$app" || fail "Could not move FindWiz into $applications."
        if [ ! -L "$cli" ]; then ln -s "$cli_target" "$cli"; fi
        # Releases before the fwz shortcut ship only findwiz-cli.
        if [ -x "$shortcut_target" ] && [ ! -L "$shortcut" ]; then ln -s "$shortcut_target" "$shortcut"; fi
        printf 'FindWiz is available at %s.\n' "$app"
        ;;
esac
if [ -e "$bin/fwz" ]; then
    printf '%s\n' 'Run "$HOME/.local/bin/fwz" --help (or findwiz-cli), or add "$HOME/.local/bin" to PATH.'
else
    printf '%s\n' 'Run "$HOME/.local/bin/findwiz-cli" --help, or add "$HOME/.local/bin" to PATH.'
fi

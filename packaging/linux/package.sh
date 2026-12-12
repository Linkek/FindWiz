#!/usr/bin/env bash
set -euo pipefail

version=$1
binaries=$(realpath "$2")
notices=$(realpath "$3")
mkdir -p "$4"
output=$(realpath "$4")
repo=$(cd -- "$(dirname -- "$0")/../.." && pwd)
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT

portable="$stage/portable"
deb="$stage/deb"
desktop=io.github.linkek.findwiz

mkdir -p "$portable/share/applications" "$portable/share/icons/hicolor/scalable/apps"
install -m 755 "$binaries/findwiz" "$binaries/findwiz-cli" "$binaries/fwz" "$portable/"
install -m 644 "$repo/LICENSE" "$notices/THIRD-PARTY-NOTICES.txt" "$notices/COPYRIGHT-library.html" "$portable/"
install -m 644 "$repo/packaging/linux/$desktop.desktop" "$portable/share/applications/"
install -m 644 "$repo/assets/findwiz.svg" "$portable/share/icons/hicolor/scalable/apps/$desktop.svg"
if [[ -x "$binaries/findwiz-provider" ]]; then
    install -m 755 "$binaries/findwiz-provider" "$portable/"
    install -Dm 644 "$repo/integrations/gnome/$desktop.search-provider.ini" \
        "$portable/share/gnome-shell/search-providers/$desktop.search-provider.ini"
    install -Dm 644 "$repo/integrations/gnome/$desktop.SearchProvider.service" \
        "$portable/share/dbus-1/services/$desktop.SearchProvider.service"
fi

desktop-file-validate "$portable/share/applications/$desktop.desktop"
tar -czf "$output/findwiz-linux-x64.tar.gz" -C "$portable" .

mkdir -p "$deb/DEBIAN" "$deb/usr/bin" "$deb/usr/share/doc/findwiz" "$stage/debian"
install -m 755 "$portable"/findwiz* "$portable/fwz" "$deb/usr/bin/"
cp -a "$portable/share/." "$deb/usr/share/"
install -m 644 "$portable/LICENSE" "$deb/usr/share/doc/findwiz/copyright"
install -m 644 "$portable/THIRD-PARTY-NOTICES.txt" "$portable/COPYRIGHT-library.html" "$deb/usr/share/doc/findwiz/"

cat > "$stage/debian/control" <<'CONTROL'
Source: findwiz
Maintainer: FindWiz contributors <Linkek@users.noreply.github.com>

Package: findwiz
Architecture: amd64
Description: Fast local search for files and folders by name
CONTROL
dependencies=$(cd -- "$stage" && dpkg-shlibdeps -O "$deb"/usr/bin/findwiz* "$deb/usr/bin/fwz")
dependencies=${dependencies#shlibs:Depends=}

cat > "$deb/DEBIAN/control" <<CONTROL
Package: findwiz
Version: $version
Architecture: amd64
Section: utils
Priority: optional
Maintainer: FindWiz contributors <Linkek@users.noreply.github.com>
Homepage: https://linkek.github.io/FindWiz/
Depends: $dependencies, libegl1, libgl1, libwayland-client0, libwayland-cursor0, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0, libxrandr2, xdg-utils
Recommends: libgl1-mesa-dri
Description: Fast local search for files and folders by name
 FindWiz provides a graphical search window and a command-line interface
 (findwiz-cli, also available as fwz) for searching a local index of
 selected folders.
CONTROL

chmod 755 "$deb"
dpkg-deb --root-owner-group --build "$deb" "$output/findwiz-linux-x64.deb"

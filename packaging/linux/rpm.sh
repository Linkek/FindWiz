#!/usr/bin/env bash
set -euo pipefail

version=$1
output=$(realpath "$2")
repo=$(cd -- "$(dirname -- "$0")/../.." && pwd)
deb="$output/findwiz-linux-x64.deb"

[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
[[ "$(dpkg-deb -f "$deb" Package)" == findwiz ]]
[[ "$(dpkg-deb -f "$deb" Version)" == "$version" ]]
[[ "$(dpkg-deb -f "$deb" Architecture)" == amd64 ]]

stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT

# Keep one Linux payload. RPM derives linked dependencies from the ELF
# binaries and adds capabilities for libraries opened at runtime.
dpkg-deb --extract "$deb" "$stage/payload"
cat > "$stage/findwiz.spec" <<SPEC
%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}

Name: findwiz
Version: $version
Release: 1
Summary: Fast local search for files and folders by name
License: LicenseRef-FindWiz-1.0
URL: https://linkek.github.io/FindWiz/
BuildArch: x86_64
Requires: libEGL.so.1()(64bit), libGL.so.1()(64bit)
Requires: libwayland-client.so.0()(64bit), libwayland-cursor.so.0()(64bit)
Requires: libX11.so.6()(64bit), libX11-xcb.so.1()(64bit), libxcb.so.1()(64bit)
Requires: libXcursor.so.1()(64bit), libXi.so.6()(64bit), libXrandr.so.2()(64bit)
Requires: libxkbcommon.so.0()(64bit), libxkbcommon-x11.so.0()(64bit), xdg-utils
Recommends: mesa-dri-drivers

%description
FindWiz searches a local index of selected folders through a graphical
window, a command-line interface, or the GNOME Shell search provider.

%install
mkdir -p "%{buildroot}"
cp -a "\$RPM_PAYLOAD/usr" "%{buildroot}/"

%files
%{_bindir}/findwiz
%{_bindir}/findwiz-cli
%{_bindir}/findwiz-provider
%{_bindir}/fwz
%{_datadir}/applications/io.github.linkek.findwiz.desktop
%{_datadir}/icons/hicolor/scalable/apps/io.github.linkek.findwiz.svg
%{_datadir}/dbus-1/services/io.github.linkek.findwiz.SearchProvider.service
%{_datadir}/gnome-shell/search-providers/io.github.linkek.findwiz.search-provider.ini
%dir %{_datadir}/doc/findwiz
%license %{_datadir}/doc/findwiz/copyright
%doc %{_datadir}/doc/findwiz/THIRD-PARTY-NOTICES.txt
%doc %{_datadir}/doc/findwiz/COPYRIGHT-library.html
SPEC

RPM_PAYLOAD="$stage/payload" rpmbuild -bb --define "_topdir $stage" "$stage/findwiz.spec"
package="$stage/RPMS/x86_64/findwiz-$version-1.x86_64.rpm"
[[ "$(rpm -qp --qf '%{NAME} %{VERSION} %{RELEASE} %{ARCH}' "$package")" == "findwiz $version 1 x86_64" ]]
requires=$(rpm -qp --requires "$package")
grep -Fq 'libc.so.6(GLIBC_' <<< "$requires"
rpmkeys --checksig --nosignature "$package"

mkdir "$stage/check"
rpm2cpio "$package" | (cd -- "$stage/check" && cpio -id --quiet)
diff -qr "$stage/payload/usr" "$stage/check/usr"
[[ -x "$stage/check/usr/bin/findwiz" ]]
desktop-file-validate "$stage/check/usr/share/applications/io.github.linkek.findwiz.desktop"
python3 "$repo/packaging/test-cli.py" "$stage/check/usr/bin/findwiz-cli" "$version"
python3 "$repo/packaging/test-cli.py" "$stage/check/usr/bin/fwz" "$version"
[[ "$("$stage/check/usr/bin/findwiz-provider" --version)" == "findwiz-provider $version" ]]

install -m 644 "$package" "$output/findwiz-linux-x64.rpm"

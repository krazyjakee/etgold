#!/usr/bin/env bash
# Package the same staging directory as the portable Linux archive.
# Usage: bash dist/linux/package.sh dist/etgold-linux-x86_64 0.3.0
set -euo pipefail

stage=$(realpath "${1:?missing Linux stage directory}")
artifact=$(basename "$stage")
case "$artifact" in
  etgold-linux-x86_64) arch=x86_64; deb_arch=amd64 ;;
  etgold-linux-aarch64) arch=aarch64; deb_arch=arm64 ;;
  *) echo "Unsupported Linux stage: $artifact" >&2; exit 1 ;;
esac
# Both package managers sort ~rc1 before the corresponding stable version.
version=${2:?missing version}
version=${version/-/~}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root="$work/payload"
doc="$root/usr/share/doc/etgold"
install -Dm755 "$stage/etgold" "$root/usr/bin/etgold"
cp -R "$stage/share" "$root/usr/"
install -d "$doc"
install -m644 "$stage"/{CHANGELOG.md,QUICKSTART.md,THIRD_PARTY_LICENSES.md,OFL.txt,docs/manual.html} "$doc/"
install -m644 "$stage/LICENSE" "$doc/copyright"

# Derive the libc floor from each binary, including when repackaging older releases.
glibc=$(LC_ALL=C readelf -V "$stage/etgold" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -1)
installed_size=$(du -sk "$root/usr" | cut -f1)
mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<CONTROL
Package: etgold
Version: $version-1
Section: games
Priority: optional
Architecture: $deb_arch
Maintainer: ETGold contributors <krazyjakee@users.noreply.github.com>
Homepage: https://etgold.app/
Installed-Size: $installed_size
Depends: libc6 (>= ${glibc#GLIBC_}), libgcc-s1, libasound2t64 | libasound2, libudev1, libvulkan1, libxkbcommon0, libx11-6, libxi6, libxcursor1, libxrandr2, libwayland-client0
Description: Modern Wolfenstein: Enemy Territory client
 Play on classic Enemy Territory, ET:Legacy and ETGold Native servers.
 The first-launch wizard helps locate or download the base game data.
CONTROL
dpkg-deb --root-owner-group -Zxz -z4 --build "$root" "$artifact.deb"

# Keep the released ELF intact. RPM derives its shared library requirements
# from the ELF, except for dynamically loaded display and graphics libraries.
cat > "$work/etgold.spec" <<'SPEC'
%global __os_install_post %{nil}
%global debug_package %{nil}
Name: etgold
Version: %{app_version}
Release: 1
Summary: Modern Wolfenstein: Enemy Territory client
License: GPL-3.0-or-later
URL: https://etgold.app/
Requires: libvulkan.so.1()(64bit), libxkbcommon.so.0()(64bit), libwayland-client.so.0()(64bit)
Requires: libX11.so.6()(64bit), libXi.so.6()(64bit), libXcursor.so.1()(64bit), libXrandr.so.2()(64bit)

%description
Play on classic Enemy Territory, ET:Legacy and ETGold Native servers.
The first-launch wizard helps locate or download the base game data.

%install
mkdir -p "%{buildroot}"
cp -R "%{_topdir}/payload/usr" "%{buildroot}/"

%files
%defattr(-,root,root,-)
/usr/bin/etgold
/usr/share/applications/etgold.desktop
/usr/share/metainfo/com.cattrall.etgold.metainfo.xml
/usr/share/icons/hicolor/*/apps/etgold.*
/usr/share/doc/etgold
SPEC
rpmbuild -bb --target "$arch" --define "_topdir $work" \
  --define "app_version $version" "$work/etgold.spec"
mv "$work/RPMS/$arch/"*.rpm "$artifact.rpm"

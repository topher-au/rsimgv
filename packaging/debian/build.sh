#!/bin/bash
# Builds rsimgv-VERSION-ARCH.deb. Run it on Debian 13, as the release workflow does in a container;
# install-deps.sh lists what it needs.
#
# The build tree and the package staging tree are kept in build-debian/ between runs, so that only what
# changed is rebuilt. The package follows the Arch package (packaging/arch/PKGBUILD): the libraries the
# binary links are recorded by dpkg-shlibdeps, and the Python plugins' runtime (PyGObject and the GTK and
# libadwaita typelibs) is added by hand, as no linked library stands for it.
#
#   packaging/debian/build.sh [OUTPUT_DIR]     default: dist
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
out=$(realpath -m "${1:-dist}")

version=$("$root/scripts/version.sh")
work=$root/build-debian
stage=$work/package
mkdir -p "$out"

if [ -d "$work/build/meson-private" ]; then
  meson setup "$work/build" --reconfigure --prefix=/usr --buildtype=release -Dpython=enabled
else
  meson setup "$work/build" --prefix=/usr --buildtype=release -Dpython=enabled
fi
meson compile -C "$work/build"

rm -rf "$stage"
DESTDIR="$stage" meson install -C "$work/build"
# A development checkout may hold bytecode that the plugins' own Python left beside their sources.
find "$stage/usr/share/rsimgv/plugins" -name __pycache__ -prune -exec rm -rf {} +
strip "$stage/usr/bin/rsimgv"
# meson install recompiles the schemas under DESTDIR, but do it again so the package never ships without them.
glib-compile-schemas "$stage/usr/share/glib-2.0/schemas"
install -Dm644 LICENSE "$stage/usr/share/doc/rsimgv/copyright"

arch=$(dpkg --print-architecture)
depends=$(cd "$stage" && dpkg-shlibdeps -O usr/bin/rsimgv | sed -n 's/^shlibs:Depends=//p')
depends="$depends, python3-gi, gir1.2-gtk-4.0, gir1.2-adw-1"

mkdir -p "$stage/DEBIAN"
cat > "$stage/DEBIAN/control" <<EOF
Package: rsimgv
Version: $version
Architecture: $arch
Maintainer: Topher Sheridan <topher-au@users.noreply.github.com>
Section: graphics
Priority: optional
Depends: $depends
Installed-Size: $(du -sk "$stage" | cut -f1)
Homepage: https://github.com/topher-au/rsimgv
Description: Integrated file explorer and media viewer for GNOME
 rsimgv puts a folder tree, a thumbnail grid, a full picture and video viewer
 and a playlist in one window.
EOF

rm -f "$out/rsimgv_${version}_${arch}.deb"
dpkg-deb --build --root-owner-group "$stage" "$out/rsimgv_${version}_${arch}.deb"
echo "$out/rsimgv_${version}_${arch}.deb"

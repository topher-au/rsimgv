#!/bin/bash
# Installs what build.sh needs on Debian 14 (forky), the AppImage's build environment. The Containerfile and the
# release workflow both run it, so the list is kept in one place.
#
# The AppImage runs only on systems whose glibc is as new as the build environment's, which is 2.43 here.
# Debian 14 ships GTK 4.24, libadwaita 1.10 and libmpv 0.42, above the 4.14 and 1.6 that rsimgv needs.
# (Debian 13's GTK 4.18 cannot be used: see the Containerfile.)
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

apt-get update
apt-get install -y --no-install-recommends \
  build-essential ca-certificates curl git meson ninja-build \
  patchelf pkg-config sassc xz-utils \
  libadwaita-1-dev libglib2.0-dev libgtk-4-dev libmpv2 librsvg2-common \
  libbz2-dev libcairo2-dev libexpat1-dev libffi-dev libgirepository-2.0-dev liblzma-dev libsqlite3-dev libssl-dev \
  libzimg-dev zlib1g-dev \
  gir1.2-adw-1 gir1.2-freedesktop gir1.2-gdkpixbuf-2.0 gir1.2-glib-2.0 gir1.2-graphene-1.0 gir1.2-gtk-4.0 \
  gir1.2-harfbuzz-0.0 gir1.2-pango-1.0
# Only mpv's headers, pkg-config file and library are needed to build (Meson's mpv dependency is
# non-static pkg-config, and mpv.pc lists everything else under Requires.private). libmpv-dev would
# pull in the -dev package of everything mpv can use, so unpack it without its dependencies instead;
# libmpv2, installed above, provides the library its libmpv.so symlink points at.
tmp=$(mktemp -d)
(cd "$tmp" && apt-get download libmpv-dev >/dev/null && dpkg -x libmpv-dev_*.deb /)
rm -rf "$tmp"
sed -i '/^Requires.private:/d' /usr/lib/*/pkgconfig/mpv.pc

rm -rf /var/lib/apt/lists/*

# The linuxdeploy GTK plugin copies these module directories unconditionally, but they only exist when some other
# package installs modules into them. The build runs as an ordinary user, which cannot create them, so they are made here.
mkdir -p "$(pkg-config --variable=libdir gtk4)/gtk-4.0" "$(pkg-config --variable=gdk_pixbuf_moduledir gdk-pixbuf-2.0)"

# rust-toolchain.toml pins the compiler, which Debian does not package. rustup installs it on first use.
if ! command -v rustup > /dev/null; then
  curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none --no-modify-path
fi

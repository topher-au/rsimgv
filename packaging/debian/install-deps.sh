#!/bin/bash
# Installs what packaging/debian/build.sh needs on Debian 13 (trixie). Run it as root, in a Debian 13 container
# or on the host; the release workflow runs it in the former.
#
# Debian 13 ships GTK 4.18, libadwaita 1.7 and libmpv 0.40, above the 4.14 and 1.6 that rsimgv needs, so the
# package built here runs on Debian 13 and anything whose libraries are at least as new.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

apt-get update
apt-get install -y --no-install-recommends \
  build-essential ca-certificates clang curl dpkg-dev file git libclang-dev meson ninja-build \
  pkg-config sassc \
  libadwaita-1-dev libglib2.0-dev libgtk-4-dev libmpv-dev libopencv-dev libsqlite3-dev \
  libpython3-dev python3-gi
rm -rf /var/lib/apt/lists/*

# rust-toolchain.toml pins the compiler, which Debian does not package. rustup installs it on first use.
if ! command -v rustup > /dev/null; then
  curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none --no-modify-path
fi

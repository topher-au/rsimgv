#!/bin/bash
# Builds the AppImage in a Debian 13 container, so that the build does not depend on the host's distribution.
#
#   packaging/appimage/build-in-container.sh [OUTPUT_DIR]     default: dist
#
# Needs podman (or docker, with CONTAINER_ENGINE=docker). The build directory is build-appimage-trixie, kept between
# runs like build-appimage is.
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
engine=${CONTAINER_ENGINE:-podman}
out=$(realpath -m "${1:-dist}")
mkdir -p "$out"

# The compiler versions come from the files cargo itself reads, so the image and the build cannot disagree. The SVP
# plugins' submodule pins a toolchain of its own. The main one is imported from the official Rust image (see the
# Containerfile); the rest are installed into it.
toolchains=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml third_party/open-svpflow/rust-toolchain.toml | sort -u | tr '\n' ' ')
rust_version=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
image=rsimgv-appimage-builder
"$engine" build --build-arg "RUST_VERSION=$rust_version" --build-arg "RUST_TOOLCHAINS=$toolchains" -t "$image" -f packaging/appimage/Containerfile packaging/appimage

# The build runs as the calling user, so that what it leaves in the source tree belongs to them, not to root. The
# source is mounted read-write, as the build directory lives in it, and the output directory is mounted apart so that
# it may be anywhere. The downloaded crates are kept in the build directory.
work=build-appimage-trixie
mkdir -p "$root/$work/cargo-home"
"$engine" run --rm --user "$(id -u):$(id -g)" \
  -v "$root:/src" -v "$out:/out" \
  -e HOME=/tmp -e CARGO_HOME=/src/$work/cargo-home -e RSIMGV_APPIMAGE_WORK=/src/$work -w /src \
  "$image" packaging/appimage/build.sh /out

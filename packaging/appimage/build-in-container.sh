#!/bin/bash
# Builds the rsimgv AppImage inside an Arch container, so the build does not depend on the
# host's distribution, toolchain or Python. The image is built from Containerfile (cached
# between runs), and build.sh runs inside it: it builds a pinned CPython with PyGObject for
# the Python plugins, VapourSynth against that interpreter for SVP, then rsimgv itself with
# Cargo (which embeds the open-svpflow SVP plugins built from the submodule), and bundles
# everything with linuxdeploy.
#
#   packaging/appimage/build-in-container.sh [OUTPUT_DIR]     default: dist
#
# Needs podman (or docker; set CONTAINER_ENGINE to choose). x86_64 only: linuxdeploy and the
# libraries are fetched for that architecture.
#
# RSIMGV_APPIMAGE_WORK sets the cached build directory (default: build-appimage in the repo:
# the downloaded tools, the built Python and VapourSynth, Cargo's caches and target dir). It
# is mounted into the container at /work, so it may be anywhere.
# RSIMGV_APPIMAGE_IMAGE sets the builder image's name (default: rsimgv-appimage-builder).
# RSIMGV_APPIMAGE_SKIP_IMAGE_BUILD=1 reuses an image already present under that name instead
# of building it (the release workflow restores one from its cache this way); it is the
# caller's responsibility that the image matches the current Containerfile and toolchains.
set -euo pipefail

cd "$(dirname "$0")/../.."
root=$PWD
out=$(realpath -m "${1:-dist}")
work=$(realpath -m "${RSIMGV_APPIMAGE_WORK:-$root/build-appimage}")
image=${RSIMGV_APPIMAGE_IMAGE:-rsimgv-appimage-builder}

if [ "$(uname -m)" != x86_64 ]; then
    echo "the AppImage build supports x86_64 only (this is $(uname -m))" >&2
    exit 1
fi

engine=${CONTAINER_ENGINE:-}
if [ -z "$engine" ]; then
    if command -v podman >/dev/null 2>&1; then
        engine=podman
    elif command -v docker >/dev/null 2>&1; then
        engine=docker
    else
        echo "no container engine found: install podman or docker, or set CONTAINER_ENGINE" >&2
        exit 1
    fi
fi

# The SVP plugins are built by build.rs from the submodule, so it must be present before the
# container starts; its toolchain is read from files cargo itself reads, so the image and the
# build cannot disagree.
if [ ! -f third_party/open-svpflow/Cargo.toml ]; then
    git submodule update --init third_party/open-svpflow
fi
if [ -n "${RSIMGV_APPIMAGE_SKIP_IMAGE_BUILD:-}" ]; then
    echo "RSIMGV_APPIMAGE_SKIP_IMAGE_BUILD is set: reusing the existing $image image"
else
    toolchains=$(sed -n 's/^channel = "\(.*\)"$/\1/p' \
        rust-toolchain.toml third_party/open-svpflow/rust-toolchain.toml | sort -u | tr '\n' ' ')
    rust_version=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)

    "$engine" build \
        --build-arg "RUST_VERSION=$rust_version" \
        --build-arg "RUST_TOOLCHAINS=$toolchains" \
        -t "$image" -f packaging/appimage/Containerfile packaging/appimage
fi

mkdir -p "$out" "$work/cargo-home"

# The build runs as the container's root. Under podman that maps to the calling user on the
# host, so nothing built here ends up owned by anyone else; under docker it is real root, so
# the work and output directories are handed back below. Running as the calling uid instead
# does not work: linuxdeploy's GTK plugin copies system files with `cp --archive`, and
# preserving the ownership of root-owned files as an unprivileged user (or under a keep-id
# user namespace, where root is unmapped) fails with EOVERFLOW. HOME is /tmp because the
# container has no user account for the calling uid.
set +e
"$engine" run --rm \
    -v "$root:/src" -v "$work:/work" -v "$out:/out" \
    -e HOME=/tmp -e CARGO_HOME=/work/cargo-home -e RSIMGV_APPIMAGE_WORK=/work \
    -w /src \
    "$image" packaging/appimage/build.sh /out
run_status=$?
set -e

if [ "$engine" = docker ]; then
    "$engine" run --rm -v "$work:/work" -v "$out:/out" "$image" \
        chown -R "$(id -u):$(id -g)" /work /out || true
fi
exit "$run_status"

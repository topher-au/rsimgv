#!/bin/bash
# Builds VapourSynth (the core library, VSScript and the Python module) into the bundled interpreter built by
# build-python.sh, in WORK/python.
#
#   packaging/appimage/build-vapoursynth.sh WORK
#
# mpv's vapoursynth filter dlopens libvsscript at run time, so an unbundled AppImage loads the host's. That
# library drives its own libpython; where the host's Python is a different minor version than the bundled
# interpreter's, the process ends up with two libpythons and segfaults while VSScript initialises (without
# VSScript's path being forced by VSSCRIPT_PATH, which the AppRun hook unsets). Building it against the bundled
# interpreter makes its libpython the bundled one. Meson's install puts the libraries and the Python module
# together in the interpreter's site-packages/vapoursynth directory, which build.sh copies into the bundle
# with the rest of the interpreter; build.sh also links libvsscript.so into the library directory under the
# names mpv dlopens. The result is kept between runs and only rebuilt when the pinned version changes.
#
# Needs what install-deps.sh installs, plus libzimg-dev and git (meson's wraps download their subprojects).
set -euo pipefail
work=$(realpath -m "${1:?usage: build-vapoursynth.sh WORK}")
prefix=$work/python

version=R82
version_sha256=8994fbcfa2fcaa5dc94109e547060521f60829a0899747e98e351bed72bd9611
cython_version=3.3.2
stamp="vapoursynth-$version cython-$cython_version"

if [ -f "$prefix/.vapoursynth-stamp" ] && [ "$(<"$prefix/.vapoursynth-stamp")" = "$stamp" ]; then
  echo "VapourSynth $version is already built in $prefix"
  exit 0
fi

python=$prefix/bin/python3
export PATH="$prefix/bin:$PATH"
export PKG_CONFIG_PATH="$prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"

rm -rf "$work/vapoursynth-src"
mkdir -p "$work/vapoursynth-src"
cd "$work/vapoursynth-src"
tarball=$version.tar.gz
curl -sfLO "https://github.com/vapoursynth/vapoursynth/archive/refs/tags/$tarball"
echo "$version_sha256  $tarball" | sha256sum -c -
tar xf "$tarball"
cd "vapoursynth-$version"

"$python" -I -m pip install --quiet "cython==$cython_version"
# -fpermissive for the system Vulkan headers (which libmpv-dev pulls in): they type pNext as const void*, and
# gpufilter.h assigns it to a void* field. VapourSynth's bundled header fallback never engages while a system
# vulkan dependency is found, as its wrap provides no dependency name for meson to fall back to.
CXXFLAGS=-fpermissive meson setup build --prefix="$prefix" --buildtype=release > "$work/vapoursynth-configure.log"
meson compile -C build > "$work/vapoursynth-make.log"
meson install -C build > "$work/vapoursynth-install.log"

# Only the libraries and the Python module are used at run time; the headers, the pkg-config file and the
# vspipe tool meson installs beside them are not.
site_packages=$("$python" -I -c 'import sysconfig; print(sysconfig.get_path("platlib"))')
rm -rf "$site_packages/vapoursynth/include" "$site_packages/vapoursynth/pkgconfig" "$site_packages/vapoursynth/vspipe" \
  "$site_packages/vapoursynth/__pycache__"
test -f "$site_packages/vapoursynth/libvsscript.so"
"$python" -I -c 'import vapoursynth'

echo "$stamp" > "$prefix/.vapoursynth-stamp"
echo "Built VapourSynth $version in $prefix"

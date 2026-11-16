#!/bin/bash
# Builds the CPython and PyGObject that the AppImage bundles for Python plugins, into WORK/python.
#
#   packaging/appimage/build-python.sh WORK
#
# The interpreter is built from a pinned tarball, not taken from the distribution: Arch moves to the newest CPython
# before the GNOME runtime does, and the Flatpak runs on the runtime's CPython. PYTHON_VERSION must stay on the same
# minor version as the runtime (the Flatpak workflow checks this). The result is kept between runs and only rebuilt
# when the pinned versions change.
#
# CPython 3.13 does not support OpenSSL 4, which Arch now ships, so it is built against the openssl-3 package.
# Needs: base-devel, openssl-3, libffi, zlib, bzip2, xz, sqlite, expat, gobject-introspection, cairo, curl.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(realpath -m "${1:?usage: build-python.sh WORK}")
prefix=$work/python

python_version=$(<"$here/PYTHON_VERSION")
python_sha256=f4b1bfb3c79b5bb11b8d228a12504163b4c0dab4d679828d8f5f26b6cb6ab35d
pygobject_version=3.56.3
pycairo_version=1.29.2
stamp="$python_version pygobject-$pygobject_version pycairo-$pycairo_version"

if [ -f "$prefix/.stamp" ] && [ "$(<"$prefix/.stamp")" = "$stamp" ]; then
  echo "Python $python_version is already built in $prefix"
  exit 0
fi

rm -rf "$prefix" "$work/python-src"
mkdir -p "$work/python-src"
cd "$work/python-src"
tarball=Python-$python_version.tar.xz
curl -sfLO "https://www.python.org/ftp/python/$python_version/$tarball"
echo "$python_sha256  $tarball" | sha256sum -c -
tar xf "$tarball"
cd "Python-$python_version"

# The rpath is quoted twice so that the Makefile passes a literal $ORIGIN to the linker. It lets libpython and the
# extension modules find each other wherever the tree is placed, so the AppImage needs no LD_LIBRARY_PATH.
PKG_CONFIG_PATH=/usr/lib/openssl-3/pkgconfig ./configure --prefix="$prefix" --enable-shared \
  LDFLAGS='-Wl,-rpath,\$$ORIGIN/../lib' > "$work/python-configure.log"
make -j"$(nproc)" > "$work/python-make.log"
make install > "$work/python-install.log"

python=$prefix/bin/python3
"$python" -I -c 'import ssl, sqlite3, ctypes, zlib, bz2, lzma'

# PyGObject and pycairo are built against this interpreter. Neither bundles a pkg-config file for itself.
export PKG_CONFIG_PATH=$prefix/lib/pkgconfig
"$python" -I -m pip install --quiet meson-python meson ninja
"$python" -I -m pip install --quiet --no-build-isolation "pycairo==$pycairo_version" "pygobject==$pygobject_version"

# build.rs asks pkg-config for pygobject-3.0 to find pygobject.h, which pip installs but does not describe.
header_dir=$("$python" -I -c "import sysconfig, os; print(os.path.join(sysconfig.get_paths()['include'], 'pygobject', 'pygobject-3.0'))")
test -f "$header_dir/pygobject.h"
cat > "$prefix/lib/pkgconfig/pygobject-3.0.pc" <<EOF
Name: pygobject-3.0
Description: Python bindings for GObject, as built for the AppImage
Version: $pygobject_version
Requires: glib-2.0 gobject-2.0
Cflags: -I$header_dir
EOF

echo "$stamp" > "$prefix/.stamp"
echo "Built Python $python_version in $prefix"

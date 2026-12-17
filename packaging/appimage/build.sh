#!/bin/bash
# Builds rsimgv-VERSION-x86_64.AppImage inside the container from Containerfile; run it through
# build-in-container.sh, not directly. Everything the AppImage needs at run time is built or
# copied here, so the AppImage needs nothing on the host but glibc (the container's):
#
#   - rsimgv, built with Cargo's python feature. The SVP plugins need no separate work: build.rs
#     builds open-svpflow from third_party/open-svpflow and embeds libsvpflow1_vs.so and
#     libsvpflow2_vs.so in the binary, and rsimgv writes them out when SVP is first used.
#   - A pinned CPython with PyGObject and pycairo, built from source below. PyO3 links the
#     binary against this interpreter's libpython, the PyGObject bridge is built against its
#     headers, and plugins run on it, so it is bundled beside the binary (usr/bin/python3). A
#     distribution Python would change minor version under the bundle whenever the base image
#     updates, and with it the stdlib layout copied in.
#   - VapourSynth built against that same interpreter. SVP runs through libmpv's vapoursynth
#     filter, which dlopens libvsscript and drives a libpython in-process: if that were the
#     host's libvsscript and its Python were a different minor version than the bundled
#     interpreter's, the process would hold two libpythons and segfault as VSScript
#     initialises. Building VapourSynth here, and linking its libraries into usr/lib under the
#     names mpv dlopens, keeps one interpreter.
#   - GTK, libadwaita, libmpv and their dependencies, deployed by linuxdeploy's GTK plugin.
#
#   packaging/appimage/build.sh [OUTPUT_DIR]     default: /out
#
# RSIMGV_APPIMAGE_WORK sets the build directory (default: /work, the cached volume
# build-in-container.sh mounts): tools, the built Python and VapourSynth, Cargo's caches and
# target dir live there between runs, so only what changed is rebuilt.
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
out=$(realpath -m "${1:-/out}")
work=$(realpath -m "${RSIMGV_APPIMAGE_WORK:-/work}")
mkdir -p "$out" "$work"

version=$(sed -n '/^\[package\]/,/^\[/{s/^version = "\(.*\)"$/\1/p}' Cargo.toml | head -n 1)
[ -n "$version" ] || { echo "could not read the version from Cargo.toml" >&2; exit 1; }
[ -f third_party/open-svpflow/Cargo.toml ] || {
    echo "the open-svpflow submodule is not initialised (third_party/open-svpflow)" >&2
    echo "run \`git submodule update --init\` on the host, then build-in-container.sh again" >&2
    exit 1
}

for package in gtk4 libadwaita-1 gio-2.0; do
    pkg-config --exists "$package" || {
        echo "pkg-config cannot find $package; the container image is stale, rebuild it" >&2
        exit 1
    }
done
for tool in cargo patchelf sassc strip glib-compile-resources glib-compile-schemas; do
    command -v "$tool" >/dev/null || { echo "$tool is not on PATH in the container" >&2; exit 1; }
done

# libmpv must have been built with its vapoursynth filter, or SVP has nothing to load the
# script through. Say so plainly if the container's mpv was built without it.
libmpv=$(ldconfig -p | awk '/libmpv\.so\.2 / { print $NF; exit }')
[ -n "$libmpv" ] || { echo "libmpv.so.2 not found in the container" >&2; exit 1; }
grep -a -qi vapoursynth "$libmpv" || {
    echo "$libmpv has no vapoursynth filter support; SVP frame interpolation would not work" >&2
    exit 1
}

# Pinned versions of the bundled interpreter and its extensions. The stamp in the built tree
# keys the cache on exactly these, so bump a pin by editing it here.
python_version=3.13.16
python_sha256=f4b1bfb3c79b5bb11b8d228a12504163b4c0dab4d679828d8f5f26b6cb6ab35d
pygobject_version=3.56.3
pycairo_version=1.29.2
vapoursynth_version=R82
vapoursynth_sha256=8994fbcfa2fcaa5dc94109e547060521f60829a0899747e98e351bed72bd9611
cython_version=3.3.2

python=$work/python
py_minor=$(printf '%s' "$python_version" | cut -d. -f1,2)
stamp="$python_version pygobject-$pygobject_version pycairo-$pycairo_version"

build_python() {
    if [ -f "$python/.stamp" ] && [ "$(<"$python/.stamp")" = "$stamp" ]; then
        echo "Python $python_version with PyGObject is already built in $python"
        return
    fi
    rm -rf "$python" "$work/python-src"
    mkdir -p "$work/python-src"
    cd "$work/python-src"
    tarball=Python-$python_version.tar.xz
    curl -sfLO "https://www.python.org/ftp/python/$python_version/$tarball"
    echo "$python_sha256  $tarball" | sha256sum -c -
    tar xf "$tarball"
    cd "Python-$python_version"
    # The rpath is quoted twice so the Makefile passes a literal $ORIGIN to the linker: it lets
    # libpython and the extension modules find each other wherever the tree is placed, so the
    # AppImage needs no LD_LIBRARY_PATH for the interpreter itself.
    # CPython 3.13 does not support OpenSSL 4, so where the container ships it beside OpenSSL 3
    # (Arch's openssl-3 package), the interpreter is built against that one.
    if [ -f /usr/lib/openssl-3/pkgconfig/openssl.pc ]; then
        export PKG_CONFIG_PATH="/usr/lib/openssl-3/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
    fi
    # shellcheck disable=SC2016 # $$ORIGIN must reach the linker literally, see above
    ./configure --prefix="$python" --enable-shared \
        LDFLAGS='-Wl,-rpath,\$$ORIGIN/../lib' > "$work/python-configure.log"
    make -j"$(nproc)" > "$work/python-make.log"
    make install > "$work/python-install.log"
    cd "$root"

    "$python/bin/python3" -I -c 'import ssl, sqlite3, ctypes, zlib, bz2, lzma, zipfile, http.server'

    # PyGObject and pycairo are built against this interpreter; neither installs a pkg-config
    # file for itself. pycairo goes first and on its own, because PyGObject's build needs its
    # header, and pip prepares both packages before installing either when given together.
    export PKG_CONFIG_PATH="$python/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
    "$python/bin/python3" -I -m pip install --quiet meson-python meson ninja
    "$python/bin/python3" -I -m pip install --quiet --no-build-isolation "pycairo==$pycairo_version"
    cairo_include=$("$python/bin/python3" -I -c "import cairo, os; print(os.path.join(os.path.dirname(cairo.__file__), 'include'))")
    test -f "$cairo_include/py3cairo.h"
    cat > "$python/lib/pkgconfig/py3cairo.pc" <<EOF
Name: py3cairo
Description: Python bindings for cairo, as built for the AppImage
Version: $pycairo_version
Requires: cairo
Cflags: -I$cairo_include
EOF
    "$python/bin/python3" -I -m pip install --quiet --no-build-isolation "pygobject==$pygobject_version"

    # build.rs asks pkg-config for pygobject-3.0 to find pygobject.h, which pip installs but
    # does not describe.
    header_dir=$("$python/bin/python3" -I -c "import sysconfig, os; print(os.path.join(sysconfig.get_paths()['include'], 'pygobject', 'pygobject-3.0'))")
    test -f "$header_dir/pygobject.h"
    cat > "$python/lib/pkgconfig/pygobject-3.0.pc" <<EOF
Name: pygobject-3.0
Description: Python bindings for GObject, as built for the AppImage
Version: $pygobject_version
Requires: glib-2.0 gobject-2.0
Cflags: -I$header_dir
EOF

    echo "$stamp" > "$python/.stamp"
    echo "Built Python $python_version in $python"
}

build_vapoursynth() {
    local vs_stamp="vapoursynth-$vapoursynth_version cython-$cython_version"
    if [ -f "$python/.vapoursynth-stamp" ] && [ "$(<"$python/.vapoursynth-stamp")" = "$vs_stamp" ]; then
        echo "VapourSynth $vapoursynth_version is already built in $python"
        return
    fi
    rm -rf "$work/vapoursynth-src"
    mkdir -p "$work/vapoursynth-src"
    cd "$work/vapoursynth-src"
    tarball=$vapoursynth_version.tar.gz
    curl -sfLO "https://github.com/vapoursynth/vapoursynth/archive/refs/tags/$tarball"
    echo "$vapoursynth_sha256  $tarball" | sha256sum -c -
    tar xf "$tarball"
    cd "vapoursynth-$vapoursynth_version"

    export PATH="$python/bin:$PATH"
    export PKG_CONFIG_PATH="$python/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
    "$python/bin/python3" -I -m pip install --quiet "cython==$cython_version"
    # -fpermissive for the system Vulkan headers (pulled in by libmpv's dependencies): they type
    # pNext as const void*, and gpufilter.h assigns it to a void* field.
    CXXFLAGS=-fpermissive meson setup build --prefix="$python" --buildtype=release \
        > "$work/vapoursynth-configure.log"
    meson compile -C build > "$work/vapoursynth-make.log"
    meson install -C build > "$work/vapoursynth-install.log"
    cd "$root"

    # Only the libraries and the Python module are used at run time; the headers, the pkg-config
    # file and the vspipe tool meson installs beside them are not.
    local site_packages
    site_packages=$("$python/bin/python3" -I -c 'import sysconfig; print(sysconfig.get_path("platlib"))')
    rm -rf "$site_packages/vapoursynth/include" "$site_packages/vapoursynth/pkgconfig" \
        "$site_packages/vapoursynth/vspipe" "$site_packages/vapoursynth/__pycache__"
    test -f "$site_packages/vapoursynth/libvsscript.so"
    "$python/bin/python3" -I -c 'import vapoursynth'

    echo "$vs_stamp" > "$python/.vapoursynth-stamp"
    echo "Built VapourSynth $vapoursynth_version in $python"
}

build_python
build_vapoursynth

# The build finds the bundled interpreter first, so PyO3 links its libpython and the PyGObject
# bridge is built against its headers, not against a Python on the build machine. The python
# feature is on by default; it is named so a future default change cannot quietly drop plugins.
export PATH="$python/bin:$PATH"
export PKG_CONFIG_PATH="$python/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
export PYO3_PYTHON="$python/bin/python3"
export CARGO_TARGET_DIR="$work/target"
cargo build --release --locked --features python

binary="$CARGO_TARGET_DIR/release/rsimgv"
grep -a -q 'libsvpflow1_vs\.so' "$binary" || {
    echo "$binary does not contain the embedded SVP plugins" >&2
    exit 1
}

# Assemble the AppDir by hand, as the README's install does: binary, desktop file, compiled
# schema, icons and the bundled plugins. Only what linuxdeploy adds (the shared libraries) is
# left to it below.
appdir=$work/AppDir
rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/share/applications" "$appdir/usr/share/glib-2.0/schemas" \
    "$appdir/usr/share/icons" "$appdir/usr/share/rsimgv" "$appdir/usr/lib"
install -m755 "$binary" "$appdir/usr/bin/rsimgv"
install -Dm644 data/au.topher.rsimgv.desktop "$appdir/usr/share/applications/au.topher.rsimgv.desktop"
install -m644 data/au.topher.rsimgv.gschema.xml "$appdir/usr/share/glib-2.0/schemas/"
glib-compile-schemas "$appdir/usr/share/glib-2.0/schemas"
cp -a data/icons/hicolor "$appdir/usr/share/icons/"
cp -a data/plugins "$appdir/usr/share/rsimgv/plugins"
find "$appdir/usr/share/rsimgv/plugins" -name __pycache__ -prune -exec rm -rf {} +

# The interpreter goes in before linuxdeploy runs, so it finds the libraries the extension
# modules need. CPython finds its standard library from the executable, in lib/python3.X beside
# the bin directory. The test suite, IDLE, Tk, pip and the build backends pip installed are
# left out. Bytecode is compiled now, as the bundle is read-only at run time, and marked as not
# to be checked against the sources' modification times.
lib=$appdir/usr/lib
cp -a "$python/lib/python$py_minor" "$python/lib/libpython$py_minor.so.1.0" "$lib/"
ln -sf "libpython$py_minor.so.1.0" "$lib/libpython$py_minor.so"
install -m755 "$python/bin/python$py_minor" "$appdir/usr/bin/"
ln -sf "python$py_minor" "$appdir/usr/bin/python3"
(
    cd "$lib/python$py_minor"
    rm -rf test idlelib tkinter turtledemo ensurepip config-* lib-dynload/_tkinter* \
        site-packages/pip* site-packages/meson* site-packages/ninja* site-packages/mesonbuild*
    find . -name __pycache__ -prune -exec rm -rf {} +
)
"$python/bin/python3" -I -m compileall -q -j0 --invalidation-mode unchecked-hash \
    "$lib/python$py_minor" > /dev/null

# PyGObject loads the typelibs of the bundled libraries. The GTK plugin's hook points
# GI_TYPELIB_PATH at this directory but does not fill it. A typelib from the build machine that
# does not match the bundled GTK would load and then misbehave, so the whole closure of what
# the bundled plugins use is copied.
typelibs=$lib/girepository-1.0
mkdir -p "$typelibs"
typelibdir=
for module in girepository-2.0 gobject-introspection-1.0; do
    typelibdir=$(pkg-config --variable=typelibdir "$module" 2>/dev/null || true)
    [ -n "$typelibdir" ] && [ -d "$typelibdir" ] && break
done
[ -n "$typelibdir" ] || typelibdir=$(compgen -G '/usr/lib/*/girepository-1.0' | head -n 1)
[ -d "$typelibdir" ] || { echo "could not find the GObject typelib directory" >&2; exit 1; }
for name in Adw-1 cairo-1.0 freetype2-2.0 Gdk-4.0 GdkPixbuf-2.0 GdkX11-4.0 Gio-2.0 GioUnix-2.0 \
    GLib-2.0 GLibUnix-2.0 GModule-2.0 GObject-2.0 Graphene-1.0 Gsk-4.0 Gtk-4.0 HarfBuzz-0.0 \
    Pango-1.0 PangoCairo-1.0 xlib-2.0; do
    install -m644 "$typelibdir/$name.typelib" "$typelibs/"
done

# mpv dlopens libvsscript by name when its vapoursynth filter is used, trying
# libvapoursynth-script.so first and then libvsscript.so. Only the second name is linked into
# usr/lib, and the AppRun hook below puts the interpreter's site-packages/vapoursynth directory
# first on LD_LIBRARY_PATH, so mpv loads the real library from there. That is load-bearing:
# VSScript (R82) refuses to initialize unless ~/.config/vapoursynth/vapoursynth.toml has an
# entry keyed by the exact path dladdr reports for the loaded libvsscript, mapping it to a
# Python executable and libpython. Loaded through a usr/lib symlink the reported path is the
# symlink's, which the bundled `vapoursynth config` never writes (it keys the site-packages
# path), so the filter failed with "Python executable and library path couldn't be
# determined". Loaded by its real name from site-packages the paths agree, and the automatic
# configuration VSScript runs on first use writes a matching entry. The usr/lib link remains
# as a fallback for running the tree without the hook.
#
# Deliberately no link for libvapoursynth.so.4 itself: nothing needs it in usr/lib (the python
# module finds the core through its $ORIGIN rpath in site-packages, libvsscript loads the core
# beside itself, and the SVP plugins rsimgv writes to the runtime directory take the
# VapourSynth API from the host core rather than linking it), and linuxdeploy copies the core
# there anyway as the python module's dependency. What usr/lib does need is the filter
# libraries: VapourSynth looks for libvapoursynthfilters.so beside the core library it loaded,
# which is the deployed copy in usr/lib, and nothing in the bundle links the filters, so
# linuxdeploy does not know to put them there. Without them creating a core is a fatal error,
# which taking the filters from the site-packages copy avoids wherever the core was loaded
# from. They are linked again between the two linuxdeploy runs below, in case the first
# deploy replaced them.
vs_dir="python$py_minor/site-packages/vapoursynth"
ln -sf "$vs_dir/libvsscript.so" "$lib/libvsscript.so"
for filter in libvapoursynthfilters.so libvapoursynthfilters_avx2.so libvapoursynthfilters_zn4.so; do
    ln -sf "$vs_dir/$filter" "$lib/$filter"
done

# The `vapoursynth config` command VSScript's automatic configuration runs. Meson's install
# creates no such executable (the pyproject entry point only exists in wheels), so without
# this shim the system() call in VSScript finds the host's vapoursynth CLI (or none) and
# writes an entry for the host's Python under the wrong key. The shim runs the bundled
# interpreter's module, so the entry it writes names the bundled libvsscript, executable and
# libpython.
printf '#!/bin/sh\nexec python3 -m vapoursynth "$@"\n' > "$appdir/usr/bin/vapoursynth"
chmod 755 "$appdir/usr/bin/vapoursynth"

# Download linuxdeploy and its GTK plugin once, then run them extracted: CI-style containers
# have no FUSE to mount an AppImage. The downloads run here rather than in the background;
# they are small next to the builds above.
tools=$work/tools
mkdir -p "$tools"
cd "$tools"
[ -f linuxdeploy-x86_64.AppImage ] || \
    curl -fsSL -o linuxdeploy-x86_64.AppImage \
        https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20250213-2/linuxdeploy-x86_64.AppImage
[ -f linuxdeploy-plugin-gtk.sh ] || \
    curl -fsSL -o linuxdeploy-plugin-gtk.sh \
        https://raw.githubusercontent.com/linuxdeploy/linuxdeploy-plugin-gtk/master/linuxdeploy-plugin-gtk.sh
chmod +x linuxdeploy-x86_64.AppImage linuxdeploy-plugin-gtk.sh
cd "$root"

export APPIMAGE_EXTRACT_AND_RUN=1
export PATH="$tools:$PATH"
export DEPLOY_GTK_VERSION=4
export ARCH=x86_64
export VERSION=$version
export LINUXDEPLOY_OUTPUT_VERSION=$version

# linuxdeploy bundles patchelf 0.15 and an old strip, which cannot handle the RELR relocations
# in current libraries: strip fails on them, and patchelf corrupts them so the loader segfaults.
# Swap in the container's tools.
rm -rf "$tools/squashfs-root"
(cd "$tools" && "$tools/linuxdeploy-x86_64.AppImage" --appimage-extract > /dev/null)
ln -sf "$(command -v patchelf)" "$tools/squashfs-root/usr/bin/patchelf"
ln -sf "$(command -v strip)" "$tools/squashfs-root/usr/bin/strip"

# The bundled libpython is not on the loader's path while linuxdeploy inspects the binary, and
# the extension modules are not linked into it, so both are pointed out to it. Only libpython
# goes on the loader's path: linuxdeploy also runs strip and patchelf, which must keep using
# the container's own libraries and not the bundle's.
mkdir -p "$work/ldpath"
ln -sf "$lib/libpython$py_minor.so.1.0" "$work/ldpath/"
export LD_LIBRARY_PATH="$work/ldpath${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

deploy_args=(
    --appdir "$appdir"
    --desktop-file "$appdir/usr/share/applications/au.topher.rsimgv.desktop"
    --icon-file "$root/data/icons/hicolor/256x256/apps/au.topher.rsimgv.png"
    --deploy-deps-only "$lib/python$py_minor/lib-dynload"
    --deploy-deps-only "$lib/python$py_minor/site-packages/gi"
    --deploy-deps-only "$lib/python$py_minor/site-packages/cairo"
    --deploy-deps-only "$lib/$vs_dir"
)
# The GTK plugin copies these module directories unconditionally; the Containerfile makes
# them, and this keeps a bare run of this script (outside the image) working too.
mkdir -p "$(pkg-config --variable=libdir gtk4)/gtk-4.0" \
    "$(pkg-config --variable=gdk_pixbuf_moduledir gdk-pixbuf-2.0)"

(cd "$tools" && "$tools/squashfs-root/AppRun" "${deploy_args[@]}" --plugin gtk)

# linuxdeploy's GTK hook copies this machine's schemas into the bundle, replacing ours with
# any older copy installed here. Put ours back and recompile before the AppImage is written;
# the same goes for the typelibs, in case the plugin replaced the directory.
install -m644 "$root/data/au.topher.rsimgv.gschema.xml" "$appdir/usr/share/glib-2.0/schemas/"
glib-compile-schemas "$appdir/usr/share/glib-2.0/schemas"
for name in Adw-1 Gdk-4.0 Gio-2.0 GLib-2.0 GObject-2.0 Gtk-4.0 Pango-1.0; do
    [ -f "$typelibs/$name.typelib" ] || install -m644 "$typelibdir/$name.typelib" "$typelibs/"
done
# The VapourSynth links from before the deploy, restored in case it replaced them.
ln -sf "$vs_dir/libvsscript.so" "$lib/libvsscript.so"
for filter in libvapoursynthfilters.so libvapoursynthfilters_avx2.so libvapoursynthfilters_zn4.so; do
    ln -sf "$vs_dir/$filter" "$lib/$filter"
done

# The GTK plugin's AppRun hook forces GTK_THEME, which makes GTK load its plain Adwaita theme
# instead of libadwaita's stylesheet and so breaks the app's styling, and forces the X11
# backend even on Wayland. Neither is wanted.
sed -i '/^export GTK_THEME=/d; /^export GDK_BACKEND=/d' "$appdir/apprun-hooks/linuxdeploy-plugin-gtk.sh"

# The bundled interpreter finds everything it needs beside the executable. Variables from the
# host that name another Python would only mislead it, and programs a plugin starts would
# inherit them too. VSSCRIPT_PATH names the host's VapourSynth script library outright; mpv
# loads it in preference to the bundled copy, and its libpython may not be the bundled
# interpreter's. The bundled python3 must be the one PyO3 finds on PATH, so it comes before
# the host's own entries. Bundled plugins are also named outright, so they are found whatever
# XDG_DATA_DIRS the host carries; a user's own RSIMGV_PLUGINS still wins by being set.
#
# The VapourSynth directory goes first on LD_LIBRARY_PATH so mpv's dlopen of libvsscript.so
# finds the real library there rather than the usr/lib link: VSScript keys its configuration
# by the loaded library's dladdr path, and only the real path is one the bundled
# `vapoursynth config` shim writes (see the libvsscript links above).
cat > "$appdir/apprun-hooks/rsimgv-python.sh" <<'HOOK'
unset PYTHONHOME PYTHONPATH PYTHONSTARTUP PYTHONUSERBASE PYTHONSAFEPATH PYTHONUSERSITE VSSCRIPT_PATH
export PATH="$this_dir/usr/bin:$PATH"
export LD_LIBRARY_PATH="$this_dir/usr/lib/python__PY_MINOR__/site-packages/vapoursynth${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export XDG_DATA_DIRS="$this_dir/usr/share${XDG_DATA_DIRS:+:$XDG_DATA_DIRS}"
if [ -z "${RSIMGV_PLUGINS:-}" ]; then
    export RSIMGV_PLUGINS="$this_dir/usr/share/rsimgv/plugins"
fi
HOOK
sed -i "s/__PY_MINOR__/$py_minor/" "$appdir/apprun-hooks/rsimgv-python.sh"

# Verify the bundle before it is packaged: the binary must load, the bundled interpreter must
# import what plugins and SVP need (PyGObject, cairo, VapourSynth and the stdlib modules the
# bundled plugins use), and the deployed libmpv must carry the vapoursynth filter.
export GI_TYPELIB_PATH="$typelibs"
missing=$(ldd "$appdir/usr/bin/rsimgv" | grep 'not found' || true)
if [ -n "$missing" ]; then
    echo "$missing" >&2
    echo "rsimgv has unresolved libraries in the bundle" >&2
    exit 1
fi
grep -a -qi vapoursynth "$appdir/usr/lib/libmpv.so.2" || {
    echo "the bundled libmpv has no vapoursynth filter support; SVP would not work" >&2
    exit 1
}
# The import check runs on a tree rooted at $1 (AppDir below, the extracted AppImage after
# packaging): the bundled interpreter must import what plugins and SVP need, including
# creating a VapourSynth core, which is what loads the filter libraries.
import_checks() {
    # A bare process creating the core first: with other libraries already loaded the core
    # can be created through a different search path, which would hide a missing filter
    # library that the packaged bundle would then die on.
    env -i HOME=/tmp PATH="$1/usr/bin:/usr/bin:/bin" \
        LD_LIBRARY_PATH="$1/usr/lib" \
        "$1/usr/bin/python3" -I -c 'import vapoursynth as vs; assert vs.core'
    env -i HOME=/tmp PATH="$1/usr/bin:/usr/bin:/bin" \
        LD_LIBRARY_PATH="$1/usr/lib" GI_TYPELIB_PATH="$1/usr/lib/girepository-1.0" \
        "$1/usr/bin/python3" -I -c '
import cairo, gi, vapoursynth as vs
gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gio, GLib, Gtk, Pango
import http.server, sqlite3, ssl, zipfile
assert vs.core, "VapourSynth core did not load"
print("bundled python, PyGObject, cairo and VapourSynth import cleanly")
'
}
import_checks "$appdir"

# The check the import checks cannot make: VSScript refuses to initialize mpv's filter unless
# vapoursynth.toml covers the exact dladdr path of the libvsscript mpv loads, and importing
# the python module never goes through that logic. Load libvsscript.so by name with the same
# LD_LIBRARY_PATH the AppRun hook sets, run the automatic configuration exactly as VSScript
# does (the bundled `vapoursynth config` shim on PATH), and require the written toml to carry
# an entry for the loaded path. Runs in a throwaway HOME so a host toml cannot mask a miss.
vsscript_config_check() {
    local home
    home=$(mktemp -d "$work/vsconfig.XXXXXX")
    env -i HOME="$home" PATH="$1/usr/bin:/usr/bin:/bin" \
        LD_LIBRARY_PATH="$1/usr/lib/python$py_minor/site-packages/vapoursynth:$1/usr/lib" \
        "$1/usr/bin/python3" -I -c '
import ctypes, os, tomllib
from ctypes.util import find_library
from pathlib import Path

class Dl_info(ctypes.Structure):
    _fields_ = [("dli_fname", ctypes.c_char_p), ("dli_fbase", ctypes.c_void_p),
                ("dli_sname", ctypes.c_char_p), ("dli_saddr", ctypes.c_void_p)]

lib = ctypes.CDLL("libvsscript.so")
libdl = ctypes.CDLL(find_library("dl"))
libdl.dladdr.argtypes = [ctypes.c_void_p, ctypes.POINTER(Dl_info)]
libdl.dladdr.restype = ctypes.c_int
info = Dl_info()
assert libdl.dladdr(ctypes.cast(lib.getVSScriptAPI, ctypes.c_void_p), ctypes.byref(info))
key = os.path.normpath(info.dli_fname.decode()).replace("/lib64/", "/lib/")
os.system("vapoursynth config >/dev/null 2>&1")
with open(Path.home() / ".config/vapoursynth/vapoursynth.toml", "rb") as f:
    contents = tomllib.load(f)
assert key in contents, f"no vapoursynth.toml entry for loaded libvsscript path {key}: {sorted(contents)}"
entry = contents[key]
assert all(Path(p).is_file() for p in entry[:2]), f"toml entry names missing files: {entry}"
print("VSScript automatic configuration covers", key)
'
    rm -rf "$home"
}
vsscript_config_check "$appdir"

# linuxdeploy writes the AppImage into its working directory, so this run (like the extraction
# and the deploy above) happens in the tools directory and the result is moved out of it.
(cd "$tools" && "$tools/squashfs-root/AppRun" "${deploy_args[@]}" --output appimage)

# Verify what was actually packaged, not just the AppDir it was packaged from: the second
# linuxdeploy run can change usr/lib under the symlinks above, and an AppDir that imports
# cleanly has shipped an AppImage whose VapourSynth core could not find its filters. Extract
# the AppImage and run the same imports plus the binary's own --version through its AppRun.
verify_dir=$work/verify-appimage
rm -rf "$verify_dir"
mkdir -p "$verify_dir"
(cd "$verify_dir" && "$tools/rsimgv-$version-x86_64.AppImage" --appimage-extract > /dev/null)
import_checks "$verify_dir/squashfs-root"
vsscript_config_check "$verify_dir/squashfs-root"
env -i HOME=/tmp PATH="/usr/bin:/bin" "$verify_dir/squashfs-root/AppRun" --version

mv "$tools/rsimgv-$version-x86_64.AppImage" "$out/"
chmod +x "$out/rsimgv-$version-x86_64.AppImage"
echo "$out/rsimgv-$version-x86_64.AppImage"

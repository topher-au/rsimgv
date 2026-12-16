#!/bin/bash
# Builds rsimgv-VERSION-x86_64.AppImage. Run it on Debian 14, as build-in-container.sh and the release workflow do;
# install-deps.sh lists what it needs. rsimgv needs GTK 4.14 and libadwaita 1.6, which Debian 14 exceeds.
# The AppImage bundles GTK, libadwaita, mpv and VapourSynth, but not glibc, so it runs only on systems whose
# glibc is at least as new as the build environment's: 2.43 on Debian 14. Python plugins run on a CPython that is
# built here (see build-python.sh) and bundled with PyGObject and the GObject typelibs, so the AppImage needs no
# Python on the host. VapourSynth is built against that interpreter (see build-vapoursynth.sh), because mpv
# dlopens the host's libvsscript otherwise, and the host's libpython may be a different minor version.
#
#   packaging/appimage/build.sh [OUTPUT_DIR]     default: dist
#
# RSIMGV_APPIMAGE_WORK sets the build directory (default: build-appimage). Downloads linuxdeploy and its GTK plugin.
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
out=$(realpath -m "${1:-dist}")

version=$("$root/scripts/version.sh")
work=${RSIMGV_APPIMAGE_WORK:-$root/build-appimage}
# The build directory and the downloaded tools are kept between runs, so that only what changed is rebuilt: the
# Rust build alone takes minutes from scratch. Only the bundle is made afresh.
rm -rf "$work/AppDir" "$work/tools/squashfs-root"
mkdir -p "$work/tools" "$out"

# Download linuxdeploy and its GTK plugin in the background while Python and rsimgv compile below; they are
# only needed afterwards. The wait further down fails the build if the download did.
(
  cd "$work/tools"
  { [ -f linuxdeploy-x86_64.AppImage ] || curl -fsSL -o linuxdeploy-x86_64.AppImage https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20250213-2/linuxdeploy-x86_64.AppImage; } &&
    { [ -f linuxdeploy-plugin-gtk.sh ] || curl -fsSL -o linuxdeploy-plugin-gtk.sh https://raw.githubusercontent.com/linuxdeploy/linuxdeploy-plugin-gtk/master/linuxdeploy-plugin-gtk.sh; } &&
    chmod +x linuxdeploy-x86_64.AppImage linuxdeploy-plugin-gtk.sh
) &
tools_pid=$!

"$root/packaging/appimage/build-python.sh" "$work"
python=$work/python

# Build the bundled VapourSynth in the background while rsimgv compiles below; it installs into the bundled
# interpreter and is copied into the bundle with it further down. The wait there fails the build if it did not.
"$root/packaging/appimage/build-vapoursynth.sh" "$work" &
vapoursynth_pid=$!

# The build finds the bundled interpreter first, so that PyO3 links its libpython and the PyGObject bridge is built
# against its headers, and not against the build machine's own Python.
export PATH="$python/bin:$PATH"
export PKG_CONFIG_PATH="$python/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
export PYO3_PYTHON=$python/bin/python3

if [ -d "$work/build/meson-private" ]; then
  meson setup "$work/build" --reconfigure --prefix=/usr --buildtype=release -Dpython=enabled
else
  meson setup "$work/build" --prefix=/usr --buildtype=release -Dpython=enabled
fi
meson compile -C "$work/build"
DESTDIR="$work/AppDir" meson install -C "$work/build"
# A development checkout may hold bytecode that the plugins' own Python left beside their sources.
find "$work/AppDir/usr/share/rsimgv/plugins" -name __pycache__ -prune -exec rm -rf {} +

# The interpreter goes into the bundle before linuxdeploy runs, so that it finds the libraries the extension modules
# need. CPython finds its standard library from the executable, in lib/python3.X beside the bin directory. The test
# suite, IDLE, Tk and pip are left out. Bytecode is compiled now, as the bundle is read-only at run time, and
# marked as not to be checked against the sources' modification times. VapourSynth is waited for first, as it
# installs into this interpreter.
wait "$vapoursynth_pid"
py_minor=$("$python/bin/python3" -c 'import sys; print("%d.%d" % sys.version_info[:2])')
lib=$work/AppDir/usr/lib
mkdir -p "$lib"
cp -a "$python/lib/python$py_minor" "$python/lib/libpython$py_minor.so.1.0" "$lib/"
ln -sf "libpython$py_minor.so.1.0" "$lib/libpython$py_minor.so"
# The interpreter binary goes in as well. PyO3 finds the interpreter to embed by looking up python3 on
# PATH; without a bundled one it finds the host's, and CPython then fails to locate its standard library
# (it falls back to the build-time prefix compiled into libpython, which does not exist on the host) and
# dies importing encodings. The binary's $ORIGIN/../lib rpath (see build-python.sh) finds the copy above.
install -m755 "$python/bin/python3.$py_minor" "$work/AppDir/usr/bin/"
ln -sf "python3.$py_minor" "$work/AppDir/usr/bin/python3"
(
  cd "$lib/python$py_minor"
  rm -rf test idlelib tkinter turtledemo ensurepip config-* lib-dynload/_tkinter* \
    site-packages/pip* site-packages/meson* site-packages/ninja* site-packages/mesonbuild*
  find . -name __pycache__ -prune -exec rm -rf {} +
)
"$python/bin/python3" -I -m compileall -q -j0 --invalidation-mode unchecked-hash "$lib/python$py_minor" > /dev/null

# PyGObject loads the typelibs of the bundled libraries. The GTK plugin's hook points GI_TYPELIB_PATH at this
# directory, but the plugin does not fill it. A typelib from the build machine that does not match the bundled
# GTK would load and then misbehave, so the whole closure of what plugins use is copied.
typelibs=$work/AppDir/usr/lib/girepository-1.0
mkdir -p "$typelibs"
girepository=
for module in girepository-2.0 gobject-introspection-1.0; do
  girepository=$(pkg-config --variable=typelibdir "$module" 2>/dev/null || true)
  [ -d "$girepository" ] && break
done
[ -d "$girepository" ] || { echo "could not find the GObject typelib directory" >&2; exit 1; }
for name in Adw-1 cairo-1.0 freetype2-2.0 Gdk-4.0 GdkPixbuf-2.0 GdkX11-4.0 Gio-2.0 GioUnix-2.0 GLib-2.0 GLibUnix-2.0 \
  GModule-2.0 GObject-2.0 Graphene-1.0 Gsk-4.0 Gtk-4.0 HarfBuzz-0.0 Pango-1.0 PangoCairo-1.0 xlib-2.0; do
  install -m644 "$girepository/$name.typelib" "$typelibs/"
done

# mpv dlopens libvsscript by name when its vapoursynth filter is used, trying libvapoursynth-script.so first.
# Link both names to the bundled copy in the interpreter's site-packages, so it comes from the bundle and not
# from the host, whose libpython may be another minor than the bundled interpreter's. With two libpythons in
# one process, VSScript's initialisation segfaults.
ln -sf "python$py_minor/site-packages/vapoursynth/libvsscript.so" "$lib/libvsscript.so"
ln -sf "python$py_minor/site-packages/vapoursynth/libvsscript.so" "$lib/libvapoursynth-script.so"

cd "$work/tools"
wait "$tools_pid"

# The AppImage tools are run extracted, as CI containers have no FUSE.
export APPIMAGE_EXTRACT_AND_RUN=1
export PATH="$work/tools:$PATH"
export DEPLOY_GTK_VERSION=4
export ARCH=x86_64
export VERSION=$version
export LINUXDEPLOY_OUTPUT_VERSION=$version

# linuxdeploy bundles patchelf 0.15 and an old strip, which cannot handle the RELR relocations in current Arch
# libraries: strip fails on them, and patchelf corrupts them so that the loader segfaults. Swap in the system tools.
./linuxdeploy-x86_64.AppImage --appimage-extract > /dev/null
ln -sf "$(command -v patchelf)" squashfs-root/usr/bin/patchelf
ln -sf "$(command -v strip)" squashfs-root/usr/bin/strip

# The bundled libpython is not on the loader's path while linuxdeploy inspects the binary, and the extension modules
# are not linked into it, so both are pointed out to it. Only libpython goes on the loader's path: linuxdeploy also
# runs strip and patchelf, which must keep using the system's own libraries and not the bundle's.
mkdir -p "$work/ldpath"
ln -sf "$lib/libpython$py_minor.so.1.0" "$work/ldpath/"
export LD_LIBRARY_PATH="$work/ldpath${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
deploy_args=(
  --appdir "$work/AppDir"
  --desktop-file "$work/AppDir/usr/share/applications/au.topher.rsimgv.desktop"
  --icon-file "$root/data/icons/hicolor/256x256/apps/au.topher.rsimgv.png"
  --deploy-deps-only "$lib/python$py_minor/lib-dynload"
  --deploy-deps-only "$lib/python$py_minor/site-packages/gi"
  --deploy-deps-only "$lib/python$py_minor/site-packages/cairo"
  --deploy-deps-only "$lib/python$py_minor/site-packages/vapoursynth"
)
# The GTK plugin copies these module directories unconditionally, but on Arch
# they only exist when other packages (ibus, webp-pixbuf-loader, ...) install
# modules into them, so a bare build container lacks them.
mkdir -p "$(pkg-config --variable=libdir gtk4)/gtk-4.0" \
  "$(pkg-config --variable=gdk_pixbuf_moduledir gdk-pixbuf-2.0)"
squashfs-root/AppRun "${deploy_args[@]}" --plugin gtk

# The plugin's AppRun hook forces GTK_THEME, which makes GTK load its plain Adwaita theme instead of libadwaita's
# stylesheet and so breaks the app's styling, and forces the X11 backend even on Wayland. Neither is wanted.
sed -i '/^export GTK_THEME=/d; /^export GDK_BACKEND=/d' "$work/AppDir/apprun-hooks/linuxdeploy-plugin-gtk.sh"

# The bundled interpreter finds everything it needs beside the executable. Variables from the host, which may name
# another Python, would only mislead it, and the programs a plugin starts would inherit them too. VSSCRIPT_PATH
# names the host's VapourSynth script library outright; mpv loads it in preference to the bundled copy, and its
# libpython may not be the bundled interpreter's.
cat > "$work/AppDir/apprun-hooks/rsimgv-python.sh" <<'HOOK'
unset PYTHONHOME PYTHONPATH PYTHONSTARTUP PYTHONUSERBASE PYTHONSAFEPATH PYTHONUSERSITE VSSCRIPT_PATH
# The bundled python3 must be the one PyO3 finds on PATH (see the copy into usr/bin above), so it comes
# before the host's own PATH entries; usr/bin otherwise holds only rsimgv and this python3.
export PATH="$this_dir/usr/bin:$PATH"
HOOK

# The GTK plugin copies the build machine's schemas into the bundle, replacing ours with any older copy installed
# there (such as a distribution package of rsimgv). Put ours back and recompile before the AppImage is written.
schemas=$work/AppDir/usr/share/glib-2.0/schemas
install -m644 "$root/data/au.topher.rsimgv.gschema.xml" "$schemas/"
glib-compile-schemas "$schemas"

squashfs-root/AppRun "${deploy_args[@]}" --output appimage

mv "rsimgv-$version-x86_64.AppImage" "$out/"
echo "$out/rsimgv-$version-x86_64.AppImage"

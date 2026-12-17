#!/bin/sh
# Development helper: rebuilds rsimgv with Cargo and runs it.
#
#   ./dev.sh             rebuild, then run rsimgv (extra arguments are passed to it)
#   ./dev.sh test        rebuild, then run the test suite
#   ./dev.sh gdb         rebuild, then run rsimgv under gdb (extra arguments are passed to it)
#   ./dev.sh cargo ...   run a Cargo command (for example, `./dev.sh cargo check`)
#
# The GResource bundle and the SVP plugins are embedded by build.rs, so Cargo needs nothing from
# outside. Only the GSettings schema is pointed at the target directory, so a renamed or edited
# schema is never stale and the schema beside the source is used rather than an installed one.
set -e
cd "$(dirname "$0")"

export RSIMGV_PLUGINS="$PWD/data/plugins"

target_dir="${CARGO_TARGET_DIR:-$PWD/target}"

# Linking dominates an incremental rebuild of the debug binary, and mold links it in less than half the time of the
# default linker. It is used only here, so packaging builds are unaffected. CARGO_BUILD_RUSTFLAGS is used rather than
# RUSTFLAGS, so the svpflow build keeps the flags of its own Cargo config.
if command -v mold >/dev/null 2>&1 && [ -z "${CARGO_BUILD_RUSTFLAGS:-}" ]; then
    export CARGO_BUILD_RUSTFLAGS="-C link-arg=-fuse-ld=mold"
fi

# Compiled every time, so a renamed or edited schema is never stale. It is exported before a Cargo command too, so
# `cargo run` and `cargo test` use the schema beside the source rather than an installed one that may be older.
mkdir -p "$target_dir/gschema"
glib-compile-schemas --targetdir="$target_dir/gschema" data
export GSETTINGS_SCHEMA_DIR="$target_dir/gschema"

if [ "${1:-}" = "cargo" ]; then
    shift
    exec cargo "$@"
fi

cargo build

if [ "${1:-}" = "test" ]; then
    shift
    exec cargo test -- --test-threads=1 "$@"
fi

if [ "${1:-}" = "gdb" ]; then
    shift
    # gdb starts the program without the session's D-Bus and runtime variables, so they are given to it here.
    runtime_dir="/run/user/$(id -u)"
    # gdb can crash indexing the debug info of every library, so it is given only that of the libraries worth reading,
    # which is downloaded once into the target directory.
    symbols="$target_dir/gdb-symbols"
    server="${DEBUGINFOD_URLS:-https://debuginfod.archlinux.org}"
    server="${server%% *}"
    for library in libgtk-4.so.1 libadwaita-1.so.0 libgio-2.0.so.0 libgobject-2.0.so.0 libglib-2.0.so.0; do
        id="$(readelf -n "/usr/lib/$library" | awk '/Build ID/ { print $3 }')"
        rest="${id#??}"
        file="$symbols/.build-id/${id%"$rest"}/$rest.debug"
        [ -f "$file" ] && continue
        echo "Downloading the debug info of $library..."
        mkdir -p "$(dirname "$file")"
        if curl -fL --progress-bar -o "$file.part" "$server/buildid/$id/debuginfo"; then
            mv "$file.part" "$file"
        else
            rm -f "$file.part"
            echo "Could not download the debug info of $library; its frames will have no names." >&2
        fi
    done
    # gdb normally starts the program through $SHELL, which fails when that is systemd's fallback shell, so it starts it
    # directly.
    exec rust-gdb \
        -ex "set startup-with-shell off" \
        -ex "set debuginfod enabled off" \
        -ex "set debug-file-directory $symbols" \
        -ex "set environment DBUS_SESSION_BUS_ADDRESS unix:path=$runtime_dir/bus" \
        -ex "set environment XDG_RUNTIME_DIR $runtime_dir" \
        -ex run -ex bt -ex "info threads" \
        --args "$target_dir/debug/rsimgv" "$@"
fi

exec "$target_dir/debug/rsimgv" "$@"

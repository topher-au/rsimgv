#!/bin/sh
# Compiles the GSettings schema, then runs the test suite.
#
#   scripts/test.sh                 run every test
#   scripts/test.sh NAME            run the tests whose names contain NAME
#
# The tests need a display. Without one, they run under xvfb-run.
set -eu
cd "$(dirname "$0")/.."

target_dir="${CARGO_TARGET_DIR:-$PWD/target}"
mkdir -p "$target_dir/gschema"
glib-compile-schemas --targetdir="$target_dir/gschema" data
export GSETTINGS_SCHEMA_DIR="$target_dir/gschema"

if [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; then
  exec cargo test -- --test-threads=1 "$@"
fi
exec xvfb-run -a cargo test -- --test-threads=1 "$@"

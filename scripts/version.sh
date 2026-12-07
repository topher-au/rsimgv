#!/bin/sh
# Prints the project version. It is set in one place, the version of the [package] table in Cargo.toml, which the
# app shows as well; the packaging scripts, the release workflow, the Arch PKGBUILD and the website read it from here.
set -eu
sed -n 's/^version = "\(.*\)"$/\1/p' "$(dirname "$0")/../Cargo.toml" | head -n 1

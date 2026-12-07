#!/bin/bash
# Makes a release: sets the version in Cargo.toml, which is the one place it is written, brings Cargo.lock and
# packaging/arch/.SRCINFO in line with it, commits that and tags it. Nothing is pushed.
#
#   scripts/release.sh VERSION          for example: scripts/release.sh 0.1.3
set -euo pipefail
cd "$(dirname "$0")/.."

version=${1:-}
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "usage: scripts/release.sh MAJOR.MINOR.PATCH" >&2
  exit 2
fi
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  echo "error: the working tree has uncommitted changes; commit or stash them first" >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/v$version" > /dev/null; then
  echo "error: tag v$version already exists" >&2
  exit 1
fi

sed -i "0,/^version = \".*\"$/s//version = \"$version\"/" Cargo.toml
if [ "$(scripts/version.sh)" != "$version" ]; then
  echo "error: could not set the version in Cargo.toml" >&2
  exit 1
fi
cargo update --workspace --offline
(cd packaging/arch && makepkg --printsrcinfo > .SRCINFO)

git add Cargo.toml Cargo.lock packaging/arch/.SRCINFO
git commit -m "chore: release $version"
git tag -a "v$version" -m "v$version"
echo "Made v$version. Push it with: git push origin HEAD v$version"

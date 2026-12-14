#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# gpui's own release lacks changes the apps need, so we vendor its source
# at a pinned commit and apply ours. The commit is the v0.3.0 tag's: a
# tag can be moved, a commit cannot. See VENDORED.md.
SHA="${1:-531fd5df2f7fb9c6f8406f885c5254dfa5755ba9}"

mkdir -p vendor
tarball=$(mktemp)
trap 'rm -f "$tarball"' EXIT
# -f and the unpack come before the old tree goes, so a failed download
# leaves it alone
curl -fsSL --retry 3 -o "$tarball" \
    "https://codeload.github.com/zed-industries/gpui/tar.gz/${SHA}"
rm -rf "vendor/gpui-${SHA}"
tar -xzf "$tarball" -C vendor
rm -rf vendor/gpui
mv "vendor/gpui-${SHA}" vendor/gpui

# The local patches travel as files under patches/ and are applied after
# the untar, so a fresh clone assembles the same vendor tree this
# checkout builds (and the committed Cargo.lock matches what both see).
# Every patch is recorded in VENDORED.md. A patch that no longer applies
# means the gpui pin moved through it: re-apply the change by hand, move
# the pin, and record it, before anything here can build.
shopt -s nullglob
for p in patches/*.patch; do
    git apply --whitespace=nowarn "$p"
    echo "applied $(basename "$p")"
done
echo "vendored gpui at ${SHA}"

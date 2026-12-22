#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# gpui's own release lacks changes the apps need, so we vendor its source
# at a pinned commit and apply ours. The commit is the v0.3.0 tag's: a
# tag can be moved, a commit cannot. See VENDORED.md.
PIN=531fd5df2f7fb9c6f8406f885c5254dfa5755ba9

# The identity of a vendor tree: the pin and a hash of every patch.
# build.sh compares it with vendor/gpui/.kumaui-stamp.
stamp() {
    printf '%s ' "$1"
    cat patches/*.patch 2>/dev/null | sha256sum | cut -d' ' -f1
}
if [ "${1:-}" = "--stamp" ]; then
    stamp "$PIN"
    exit 0
fi
SHA="${1:-$PIN}"

mkdir -p vendor
work=$(mktemp -d vendor/.gpui-new.XXXXXX)
tarball=$(mktemp)
trap 'rm -rf "$tarball" "$work"' EXIT
# everything happens in a scratch folder, and the old tree is replaced
# only once the download and every patch worked: a failure leaves it
# as it was, never half patched
curl -fsSL --retry 3 -o "$tarball" \
    "https://codeload.github.com/zed-industries/gpui/tar.gz/${SHA}"
tar -xzf "$tarball" -C "$work"

# The local patches travel as files under patches/ and are applied after
# the untar, so a fresh clone assembles the same vendor tree this
# checkout builds (and the committed Cargo.lock matches what both see).
# Every patch is recorded in VENDORED.md. A patch that no longer applies
# means the gpui pin moved through it: re-apply the change by hand, move
# the pin, and record it, before anything here can build.
shopt -s nullglob
for p in patches/*.patch; do
    git apply --whitespace=nowarn -p3 --directory="$work/gpui-${SHA}" "$p"
    echo "applied $(basename "$p")"
done
stamp "$SHA" > "$work/gpui-${SHA}/.kumaui-stamp"

rm -rf vendor/gpui
mv "$work/gpui-${SHA}" vendor/gpui
echo "vendored gpui at ${SHA}"

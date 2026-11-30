#!/usr/bin/env bash
# Prints one release's notes from CHANGELOG.md, for its GitHub release.
# Fails if the release has no notes, so a blank one cannot be published.
#
#   ./scripts/release-notes.sh v0.11.0
#   ./scripts/release-notes.sh v0.11.0 | gh release create v0.11.0 \
#     --verify-tag --title v0.11.0 --notes-file -
set -euo pipefail
cd "$(dirname "$0")/.."

version="${1:?usage: release-notes.sh <version, such as v0.11.0>}"

notes=$(awk -v heading="## $version (" '
  index($0, heading) == 1 { on = 1; next }
  /^## / { on = 0 }
  on
' CHANGELOG.md)

if ! grep -q '^- ' <<<"$notes"; then
  echo "release-notes: CHANGELOG.md has no notes for $version" >&2
  exit 1
fi

# drop the blank line under the heading
sed '/./,$!d' <<<"$notes"

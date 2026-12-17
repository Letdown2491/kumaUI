#!/usr/bin/env bash
# Prints one release's notes from CHANGELOG.md, for its GitHub release.
# Fails if the release has no notes or no summary line, so a blank one
# cannot be published. Ends with the Full Changelog link.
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

# the notes start with a one-line summary of the release: the first
# plain line of the section (written under ## Unreleased, it lands below
# the version lines when release.sh makes the heading)
summary=$(grep -v -E '^(kuma-[a-z-]+ [0-9]|###|- |[[:space:]]*$)' <<<"$notes" | head -1 || true)
if [ -z "$summary" ]; then
  echo "release-notes: $version has no summary line; write one at the top of its section in CHANGELOG.md" >&2
  exit 1
fi

# the summary, then the rest of the section without it, then the
# comparison with the release before
printf '%s\n\n' "$summary"
awk -v summary="$summary" '$0 == summary && !done { done = 1; next } { print }' <<<"$notes" |
  sed '/./,$!d' | cat -s
previous=$(git describe --tags --abbrev=0 --match 'v*' "$version^" 2>/dev/null || true)
if [ -n "$previous" ]; then
  printf '\n**Full Changelog**: https://github.com/Letdown2491/kumaUI/compare/%s...%s\n' "$previous" "$version"
fi

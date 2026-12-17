#!/usr/bin/env bash
# Cuts a release from CHANGELOG.md's Unreleased section.
#
# The bump is inferred from the subsections the bullets land under.
# Before 1.0, any Added or Removed infers a minor bump (at 0.x that is
# also where breaking changes ride). From 1.0, Removed infers a major
# bump if it breaks a promise (docs/compatibility.md promises nothing
# is removed before the next major version): the script asks, and
# Enter means yes. Removing something that was never promised, such as
# an environment variable, counts as Added. Added infers a minor. Only
# Changed and Fixed infer a patch. Kind decides, not amount. A change
# that breaks a promise without removing anything needs --major. The release's own
# version (the vN tag and the changelog heading) is the last tag's,
# bumped the same way; each app moves on its own. The script asks
# which apps move, bumps their
# Cargo.tomls, asks about kuma-platform if it changed since the last
# tag, inserts the release heading with the version lines,
# commits, then builds and installs through build.sh. The order is the
# fix for the parent-stamp bug (v0.4.1 and v0.5.1 both shipped binaries
# stamped with the release commit's parent and needed a manual rebuild
# at the tag before kumaOS could pin): the stamp is HEAD at build time,
# so the commit must exist before the build runs. If the build fails
# after the commit, the recovery is manual and honest: fix the build,
# rerun `./scripts/build.sh build --release`, then tag by hand.
# kumaOS is atomic (no host toolchain), so cargo only runs in the
# container.
#
#   ./scripts/release.sh                  # commit the release
#   ./scripts/release.sh --tag            # also tag vN
#   ./scripts/release.sh --major          # a major bump, whatever the changelog says
#   ./scripts/release.sh --align 1.0.0    # every app and the release to 1.0.0
#
# --align moves every app to the same version without asking, as
# kumaUI 1.0.0 does once. It must be higher than every app's version.
set -euo pipefail
cd "$(dirname "$0")/.."

APPS=(kuma-shell kuma-files kuma-term kuma-monitor)
DATE=$(date +%F)
TAG=0
MAJOR=0
ALIGN=""
while [ $# -gt 0 ]; do
  case "$1" in
    --tag) TAG=1 ;;
    --major) MAJOR=1 ;;
    --align)
      ALIGN=${2:-}
      shift
      if ! [[ "$ALIGN" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        echo "release: --align needs a version such as 1.0.0" >&2
        exit 1
      fi
      ;;
    *) echo "release: unknown argument $1" >&2; exit 1 ;;
  esac
  shift
done

# untracked files count: a new bin under src/bin/ would be built and
# installed, but not be in the tree the tag names
if [ -n "$(git status --porcelain)" ]; then
  echo "release: the working tree is not clean (untracked files count); commit, stash or remove them first" >&2
  exit 1
fi

# the Unreleased body: from its heading to the next release heading
body=$(awk '/^## Unreleased$/{on=1; next} /^## /{on=0} on' CHANGELOG.md)

if ! grep -q '^### \(Added\|Removed\|Changed\|Fixed\)' <<<"$body"; then
  echo "release: nothing to release under ## Unreleased; write the bullets first" >&2
  exit 1
fi

# the release's own version so far: the newest vN tag
last_tag=$(git tag --list 'v*' --sort=-v:refname | head -1)
last_release=${last_tag#v}
last_major=${last_release%%.*}
if [ "$MAJOR" = 1 ]; then bump="major"
elif [ -z "$ALIGN" ] && [ "${last_major:-0}" -ge 1 ] && grep -q '^### Removed' <<<"$body"; then
  read -rp "release: does something under Removed break what docs/compatibility.md promises? [Y/n] " answer
  case "$answer" in
    [Nn]*) bump="minor" ;;
    *) bump="major" ;;
  esac
elif grep -q '^### \(Added\|Removed\)' <<<"$body"; then bump="minor"
else bump="patch"
fi
count=$(grep -c '^- ' <<<"$body" || true)
if [ -n "$ALIGN" ]; then
  echo "release: $count bullet(s) under Unreleased; every app moves to $ALIGN"
else
  echo "release: $count bullet(s) under Unreleased infer a $bump bump"
fi

bump_version() { # old bump -> new
  local maj min pat
  IFS=. read -r maj min pat <<<"$1"
  case "$2" in
    major) echo "$((maj + 1)).0.0" ;;
    minor) if [ "$maj" = 0 ]; then echo "0.$((min + 1)).0"; else echo "$maj.$((min + 1)).0"; fi ;;
    patch) echo "$maj.$min.$((pat + 1))" ;;
  esac
}

# --align checks every app before changing any
if [ -n "$ALIGN" ]; then
  for app in "${APPS[@]}"; do
    old=$(grep -m1 '^version = ' "$app/Cargo.toml" | cut -d'"' -f2)
    if [ "$(printf '%s\n%s\n' "$old" "$ALIGN" | sort -V | tail -1)" != "$ALIGN" ] || [ "$old" = "$ALIGN" ]; then
      echo "release: $app is already at $old, so it can't move to $ALIGN" >&2
      exit 1
    fi
  done
fi

# from here until the commit, files change: a failure or Ctrl+C puts
# them back, so no half-made release is left in the tree
undo() {
  git checkout -- CHANGELOG.md Cargo.lock "${APPS[@]/%//Cargo.toml}" kuma-platform/Cargo.toml 2>/dev/null || true
  rm -f .CHANGELOG.tmp
  echo "release: stopped; the files it changed are back as they were" >&2
}
trap 'undo; exit 130' INT TERM
trap undo ERR

moved=0
for app in "${APPS[@]}"; do
  old=$(grep -m1 '^version = ' "$app/Cargo.toml" | cut -d'"' -f2)
  if [ -n "$ALIGN" ]; then
    new=$ALIGN
    echo "release: $app $old -> $new"
  else
    new=$(bump_version "$old" "$bump")
    read -rp "release: bump $app $old -> $new? [Y/n] " answer
    case "$answer" in n*|N*) continue ;; esac
  fi
  moved=1
  # the [package] version is the only line-start match: dependencies
  # carry their version keys inside braces or later tables
  sed -i "s/^version = \"$old\"/version = \"$new\"/" "$app/Cargo.toml"
done

if [ "$moved" = 0 ]; then
  trap - ERR INT TERM
  echo "release: no app bumped; nothing to do" >&2
  exit 1
fi

# the release's own version: the newest tag bumped the same way, so it
# never goes backwards when only an app with a lower version moves
if [ -n "$ALIGN" ]; then train=$ALIGN
elif [ -z "$last_tag" ]; then train=$(bump_version 0.0.0 "$bump")
else train=$(bump_version "$last_release" "$bump")
fi

# kuma-platform is a library the apps share, not an app: it has no
# changelog section or version line, so the changelog's bump says nothing
# about it. Ask only when it changed since the last release, and offer a
# minor bump, since at 0.x any API change needs one, even in a release
# that only fixes things for users. A bump made by hand since then counts.
platform=kuma-platform
platform_old=$(grep -m1 '^version = ' "$platform/Cargo.toml" | cut -d'"' -f2)
if [ -z "$last_tag" ]; then
  echo "release: no earlier v* tag; skipping $platform"
elif git diff --quiet "$last_tag" HEAD -- "$platform/"; then
  echo "release: $platform unchanged since $last_tag; skipping it"
elif [ "$(git show "$last_tag:$platform/Cargo.toml" | grep -m1 '^version = ' | cut -d'"' -f2)" != "$platform_old" ]; then
  echo "release: $platform already moved to $platform_old since $last_tag; skipping it"
else
  platform_new=$(bump_version "$platform_old" minor)
  read -rp "release: $platform changed since $last_tag; bump $platform_old -> $platform_new? [Y/n] " answer
  case "$answer" in
    n*|N*) ;;
    *) sed -i "s/^version = \"$platform_old\"/version = \"$platform_new\"/" "$platform/Cargo.toml" ;;
  esac
fi

# the version lines name every app's version as of this release
lines=""
for app in "${APPS[@]}"; do
  v=$(grep -m1 '^version = ' "$app/Cargo.toml" | cut -d'"' -f2)
  lines+="$app $v"$'\n'
done

# the heading goes between ## Unreleased and the bullets; the blank
# line that closed Unreleased now separates the version lines from the
# previous release heading
export REL_HEADING="## v$train ($DATE)" REL_LINES="$lines"
awk '
  /^## Unreleased$/ {
    print; print ""; print ENVIRON["REL_HEADING"]; print "";
    printf "%s", ENVIRON["REL_LINES"]; next
  }
  { print }
' CHANGELOG.md > .CHANGELOG.tmp && mv .CHANGELOG.tmp CHANGELOG.md

# the lock refresh rides the container (no host toolchain) and cargo
# update -w touches only the workspace members' versions, so the
# release commit below is self-consistent and the post-commit build
# has nothing left to rewrite
./scripts/build.sh update -w

git add CHANGELOG.md Cargo.lock "${APPS[@]/%//Cargo.toml}" "$platform/Cargo.toml"
git commit -m "release: v$train"
# committed: from here a failure leaves the commit for the user to see
trap - ERR INT TERM

# build and install: HEAD is the release commit now, so the binaries'
# stamp is the sha the tag will name, and the tree built is the tree
# the tag names
./scripts/build.sh build --release

# the stamp assert reads the installed paths (what kumaOS's stamp gate
# reads), not target/release: a stale sibling from an earlier build
# surviving there is a per-binary failure mode. All five answer, not
# just the shell.
sha=$(git rev-parse --short HEAD)
for app in kuma-shell kuma-greeter kuma-files kuma-term kuma-monitor; do
  stamp=$(~/.local/bin/"$app" --version)
  case "$stamp" in
    *"g$sha"*) ;;
    *) echo "release: $app does not answer g$sha: $stamp" >&2; exit 1 ;;
  esac
done
# a lock the build still rewrote means the tagged tree would not be the
# tree that was built
git diff --exit-code Cargo.lock

[ "$TAG" = 1 ] && git tag "v$train"
echo "release: v$train committed"

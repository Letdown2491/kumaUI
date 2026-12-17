# kumaUI

## Build

kumaOS is atomic: **there is no host toolchain**. In a new checkout, first
download gpui. Do it again when its version or `patches/` changes: `build.sh` stops until you do. It
replaces `vendor/gpui`, so check for unsaved changes there first (see
[VENDORED.md](VENDORED.md)):

    ./scripts/vendor-gpui.sh

Then always build with:

    ./scripts/build.sh build --release

This runs cargo in the `localhost/kuma-dev-rust` Podman container. The
first run builds that image and the one it is based on
(`localhost/kumaui-dev-gcc`, not kumaOS's `kuma-dev-gcc`), from
`containers/`. The base must use this computer's Fedora, or Koguma's
FFmpeg libraries will not match, so `build` checks each program with
`ldd` and installs nothing if a library is missing. Rustup and cargo's downloads are kept in named volumes, so
later builds are incremental.

**A release `build` also installs all five programs** in `~/.local/bin` (a build without `--release` installs nothing, and each program only when the build made it), with menu
entries and icons for Koguma, Higuma, and Kamuy. It makes Koguma the default
app for folders. It also puts the release versions of the menu entries and
icons in `~/.local/bin`, for kumaOS to include. For `kuma-greeter`, it
installs only the program. greetd uses the copy in the system image, so the
local one is only there to keep `--version` current. Other cargo commands,
such as `test` and `check`, install nothing. To build without installing:

    KUMA_INSTALL=0 ./scripts/build.sh build --release

Before committing, format the code and fix clippy's warnings. CI fails on either:

    ./scripts/build.sh fmt
    ./scripts/build.sh clippy --release --all-targets -- -D warnings

Don't use `cargo fmt --all`, as it also formats the copy of gpui in `vendor/`. The few lints that are turned off are in `Cargo.toml`, under `workspace.lints`. `git blame` skips the commit that first formatted the code after `git config blame.ignoreRevsFile .git-blame-ignore-revs`.

Do not build, check, or test on the host, and do not try to set up a
toolchain there. There is no `cc`, and brew's gcc-16 cannot link
(`rust-lld` cannot find the system's crti.o and glibc).

FFmpeg's bindings are made from its headers and kept in `target/`. When
the headers change, such as after updating the container, run this before
building:

    ./scripts/build.sh clean --release -p ffmpeg-sys-next

## Run / test

- Production runs the user service `kuma-shell.service`. Its drop-in
  (`~/.config/systemd/user/kuma-shell.service.d/override.conf`) points
  `ExecStart` at `~/.local/bin/kuma-shell` (which build.sh installs); the
  image's `/usr/bin/kuma-shell` stays untouched. To update it:

      ./scripts/build.sh build --release && systemctl --user restart kuma-shell

  Two shells cannot run at once: they fight over the layer surfaces and the
  logind lock listener. Never launch the binary by hand while the service is
  up; to run it by hand, stop the service first.
- The shell logs only errors unless `RUST_LOG` is set. To diagnose in
  place, make sure the override has `Environment=RUST_LOG=info`, and
  restart if you had to add it (check first, as it may be there
  already). The per-request
  `msg:` lines, the `surfaces:` recreate lines, the `session:` mirror
  transitions (`session: workspaces N (focused X), windows M (focused Y)`),
  OSD cards, and poll snapshots appear in `journalctl --user -u kuma-shell`.
  PAM unlock failures log at info level (`unlock attempt failed: ...`).
- Lock screen: `loginctl lock-session` to lock, password to unlock,
  `loginctl unlock-session` as a backdoor.
- Tests run inside the build container (no host toolchain):

      ./scripts/build.sh test --release -p kuma-shell

  Its view tests (`keys.rs`, `panel_kit.rs`) open a `gpui::TestApp` window. Keys reach only what is focused, so focus the view first. `simulate_keystroke` sends only the key press, and gpui clicks on Enter or Space when the key is released, so send the `KeyUpEvent` too, through `cx.update_window` rather than `window.update` (which holds the view the click updates).

- Koguma (`kuma-files`) runs as a plain user process, no service:

      pkill -x kuma-files; sleep 1; setsid env RUST_LOG=info \
        ~/.local/bin/kuma-files > /tmp/opencode/koguma.log 2>&1 < /dev/null &

  A bare launch restores tabs from the state file; a directory argument
  defeats restore. Two instances never fight: the second hands its dir
  over the activation socket and exits. Menu-launch equivalent: the
  desktop entry in `~/.local/share/applications/`.
- Koguma test notes (same container):

      ./scripts/build.sh test --release -p kuma-files

  - TestApp::with_text_system_and_assets(CosmicTextSystem, icons::Assets);
    `app.run_until_parked()` after open_window; `app.advance_clock(Duration)`
    passes the 150ms search debounce timer.
  - `debug_element_bounds(selector)` keys off `.debug_selector(|| ...)`,
    not `.id()`.
  - if/else render branches must share one element type: give every branch
    `.id(...)` (ids nest under the row's `.id(ix)`, staying unique).
  - `Keystroke::parse(k)` (`parse_with_os(k, OperatingSystem::Linux)` for a string that is not a literal) leaves `key_char` None; the rename and compress
    buffers insert from `key_char`, so printable-key tests must set
    `keystroke.key_char = Some(...)`.
  - The notify 8.x watch mask includes OPEN: any readdir of a watched
    dir's children fires events; the watcher pump drops
    `EventKind::Access` wholesale (else the walker's own readdir
    re-triggers the reload, a self-sustaining loop).

- The displayless smoke runs the whole surface lifecycle, the session
  mirror, and Keep awake (with a stand-in for logind, to lock) under a headless sway, in a second container image (niri cannot
  start in a container; sway stands in). It needs the release binary the
  build step produced, mounted at `/work/target`:

      podman build -t localhost/kuma-test-compositor \
        -f containers/kuma-test-compositor.containerfile containers/
      podman run --rm -v "$PWD":/work:Z localhost/kuma-test-compositor \
        /work/scripts/displayless-smoke.sh

  The terminal's smoke test (`scripts/kuma-term-smoke.sh`) uses the same image and mount.

- The memory probe (`scripts/memory-probe.sh PART`, same image and mount) repeats one kind of load and fails if the shell's memory or open files keep growing. The parts are `popups`, `panels`, `wallpapers`, `widgets`, and `outputs`. Each takes about 4 minutes, and `full` runs them all in one shell. The limits are in `scripts/memory-probe-judge.py`. If one is passed, look for the leak before raising it.

## Docs

Check the docs after changing them:

    ./scripts/check-docs.py

It finds broken links, links to headings that don't exist, missing files, and em dashes (in Markdown, in Rust, shell and Python files, and in the lines our gpui patches add). It cannot tell whether
the docs are right, so check what they say against the code. Update the
current docs in the same commit as the change they describe. Files in
`docs/research/`, `docs/handoffs/`, and the plans in `docs/` are historical.
Do not rewrite them. In an ADR, keep the original decision and add a dated
note when something changes.

## CI

`.github/workflows/ci.yml` runs on every pull request and every push to
`main`. You can also start it by hand. It has two jobs:

- **Scripts, workflows, and docs:** runs ShellCheck (errors only),
  actionlint, the docs check, and the memory probe's self-test.
- **Build and test:** uses `build.sh` to build everything, check the
  formatting and clippy's warnings, run all the tests, and check that
  Koguma builds without video and that the fuzz target builds. Then it runs the smoke
  tests for the shell and the terminal, and all five parts of the memory probe. It installs nothing.

Runs on `main` save the build cache. Pull requests can use it but not
change it. The FFmpeg bindings are made again on every run.

Keep the workflow's permissions read-only. Pin each action to a full commit,
with its version in a comment. Pin downloaded tools to a version and a
checksum. Dependabot checks the actions once a month, but not the tools, so
update those by hand. CI does not check dependencies for security problems
(#170), and it never publishes a release.

## Release

A reader-facing change lands with its changelog bullet in the same
commit: a bullet under `## Unreleased` in `CHANGELOG.md`, grouped under
`### Added`, `### Changed`, `### Fixed`, or `### Removed` (test-only and docs-only
work earns no bullet). Cut a release when the owner asks for one:

    ./scripts/release.sh

The script infers the bump from the subsections. Before 1.0: any Added or Removed is minor, and only Changed and Fixed is patch. From 1.0: for a Removed section the script asks whether it breaks what docs/compatibility.md promises (nothing is removed before 2.0). Yes, the default, is major, and no is minor, as for Added. Only Changed and Fixed is patch. A change that breaks a promise without removing anything needs `--major`. It asks which apps move, bumps their Cargo.tomls, inserts the release heading and the version lines, refreshes the lock, and commits. Then it builds and installs that commit (`--tag` also tags vN). A test in each crate fails when Cargo.toml and the changelog's newest version line disagree, so a version bump without changelog bullets will not go green.

The release's own version (vN and the changelog heading) is the newest tag's, bumped the same way. It moves to 2.0 only when a 1.0 promise breaks, so it is not the highest app version.

The script asks about one app at a time, and pressing Enter means yes. Every
app you say yes to gets the same kind of bump. `kuma-greeter` always has the
same version as kuma-shell. The script does not push anything or create the
release on GitHub.

kuma-platform is a shared library, not an app, so it has no changelog section or version line. After the app questions, the script checks whether anything under `kuma-platform/` changed since the newest `v*` tag. If it did, it offers a minor bump (any API change needs one at 0.x) and adds the crate's Cargo.toml to the release commit. If nothing changed, or the version was already raised by hand, it skips it. A kuma-platform change on its own does not make a release. kuma-platform stays at 0.x after kumaUI 1.0: it is internal, and docs/compatibility.md does not promise its API.

Each of these needs the owner's OK. Push the release commit and its tag,
and check that CI passes on that commit. This is required: never publish a release unless both smoke tests and every part of the memory probe passed on the release commit. If one probe part fails, it may be rerun once: note the failure and the rerun on the release's issue. A second failure blocks the release until the leak is found. Then create the GitHub release
with its notes from the changelog:

    ./scripts/release-notes.sh vN | gh release create vN \
      --verify-tag --title vN --notes-file -

Write a one-line summary of the release at the top of `## Unreleased` before running `release.sh`: the notes script puts it first, and stops if the changelog has no notes or no summary for that version. It ends the notes with the Full Changelog link. Check
that the release on GitHub has its notes. No files are attached: kumaOS
builds the apps from the release commit.

App versions are independent: a release bumps only the apps that moved (kuma-shell 0.10.0 can ship alongside kuma-term 0.5.1, which bumps to 0.6.0 only when its own changes earn it). The one time they line up is kumaUI 1.0.0, cut with `./scripts/release.sh --tag --align 1.0.0`, which moves every app to 1.0.0 without asking (#153, #225). After that, apps version on their own again.

## kumaOS

kumaOS (`~/Documents/kuma`, remote `Letdown2491/kumaOS`) is handled
separately from kumaUI: never write code to, commit to, or push to
that repo, locally or remotely, even when a fix belongs in the image.
Discuss the change or write a handoff prompt for a kumaOS session; the
owner lands it. (Set 2026-10-10.)

## Writing

No em dashes in documentation (README, CONTEXT.md, VENDORED.md, ADRs, and
code comments). Use commas, colons, or parentheses instead. This is a
deliberate project-owner preference (set 2026-10-02); keep it in all new
docs.

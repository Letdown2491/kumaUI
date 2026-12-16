#!/usr/bin/env bash
# The memory probe: runs the shell under one kind of load, over and over,
# and fails if its memory or its open files keep growing.
#
#   podman run --rm --device /dev/dri -v "$PWD":/work:z \
#     localhost/kuma-test-compositor /work/scripts/memory-probe.sh PART
#
# PART is one of these. Each starts a shell of its own and takes less
# than 5 minutes:
#
#   popups      notifications, and the updates panel
#   panels      the settings panel, and the launcher
#   wallpapers  the Wallpapers page over 20 4K pictures
#   widgets     custom widgets added, run and removed, and a tray item
#   outputs     displays plugged in and out
#   full        all of them in one shell (about 20 minutes)
#
# A part runs its load in rounds, and waits after each for the shell to
# give freed memory back (it does every 30 seconds). The first round
# fills the caches and is not judged. After that the same load should
# need no more memory, so what still grows is leaking.
# memory-probe-judge.py has the limits, and says what it measures.
#
# Without the GPU (--device /dev/dri) the software renderer adds a lot
# to the totals. Read the growth, not the totals.
set -euo pipefail

part="${1:-}"
case "$part" in
	popups | panels | wallpapers | widgets | outputs) parts="$part" ;;
	full) parts="popups panels wallpapers widgets outputs" ;;
	*) sed -n '2,/^set /p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 2 ;;
esac

here="$(cd "$(dirname "$0")" && pwd)"
SHELL_BIN="${SHELL_BIN:-/work/target/release/kuma-shell}"
FAKE_TRAY_BIN="${FAKE_TRAY_BIN:-/work/target/release/kuma-fake-tray}"
ROUNDS="${ROUNDS:-4}"
LOG=/tmp/kuma-shell.log
SAMPLES=/tmp/memory.tsv

fail() {
	tail -20 "$LOG" 2>/dev/null || true
	echo "FAIL: $*"
	exit 1
}

export XDG_RUNTIME_DIR=/tmp/xdg-run
export WLR_BACKENDS=headless
export WLR_LIBINPUT_NO_DEVICES=1
export WLR_RENDERER=pixman
export RUST_LOG=info
# the shell caps its own arenas (main.rs, ADR-0011), and the variable
# would win over that cap
unset MALLOC_ARENA_MAX
# a config of its own, and a fake kuma that has updates to show
export XDG_CONFIG_HOME=/tmp/xdg-config
widgets="$XDG_CONFIG_HOME/kuma-shell/widgets"
mkdir -p "$widgets" /tmp/fake-bin /tmp/walls "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
printf '[background]\nfolder = "/tmp/walls"\n' >"$XDG_CONFIG_HOME/kuma-shell/config.toml"
# decoding costs what a picture's pixels do, not its file size, so flat
# rows will do
python3 -I - <<'PY'
import struct, zlib
W, H = 3840, 2160
def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
for n in range(20):
    rows = b"".join(b"\0" + bytes((n * 12, y % 256, 128)) * W for y in range(H))
    with open(f"/tmp/walls/{n:02}.png", "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", W, H, 8, 2, 0, 0, 0))
                + chunk(b"IDAT", zlib.compress(rows, 1)) + chunk(b"IEND", b""))
PY
cat >/tmp/fake-bin/kuma <<'KUMA'
#!/bin/sh
case "$1 $2" in
  "update --check") printf '%s' '{"ok": true, "updates": {"moved": [{"name": "kernel", "from": "7.2.11", "to": "7.2.12", "severity": "important"}, {"name": "fish", "from": "4.0", "to": "4.1", "severity": "low"}, {"name": "git", "from": "2.51", "to": "2.52", "severity": null}], "security": 1, "source": "machine"}}';;
  "upgrade --check") printf '%s' '{"ok": true, "check": true, "lane": "fetch", "status": "behind", "current": false, "running": {"version": "45.9.0", "digest": "sha256:1"}, "release": {"version": "45.10.0", "digest": "sha256:2"}, "actions": []}';;
  *) echo "kuma-probe";;
esac
KUMA
chmod +x /tmp/fake-bin/kuma
export PATH="/tmp/fake-bin:$PATH"

export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
dbus-daemon --session --fork --address="$DBUS_SESSION_BUS_ADDRESS"

# a copy drops sway's file capability, which podman refuses to run
cp /usr/bin/sway /tmp/sway
/tmp/sway -c /dev/null >/tmp/sway.log 2>&1 &
for _ in $(seq 50); do
	SWAYSOCK="$(ls "$XDG_RUNTIME_DIR"/sway-ipc.* 2>/dev/null | head -1)" || true
	WAYLAND_DISPLAY="$(ls "$XDG_RUNTIME_DIR" | grep '^wayland-[0-9]*$' | head -1)" || true
	[ -S "$SWAYSOCK" ] && [ -n "$WAYLAND_DISPLAY" ] && break
	sleep 0.2
done
[ -S "$SWAYSOCK" ] || { cat /tmp/sway.log; fail "sway did not start"; }
export SWAYSOCK WAYLAND_DISPLAY

"$SHELL_BIN" >>"$LOG" 2>&1 &
shell_pid=$!
for _ in $(seq 100); do
	grep -q 'first bar up' "$LOG" && break
	sleep 0.2
done
grep -q 'first bar up' "$LOG" || fail "the shell did not open its bar"

# One sample: private memory, with what the host swapped out, and the
# open files. Shared pages of programs and libraries come and go for
# reasons of their own, so they are left out.
sample() {
	local memory files
	memory="$(awk '/^(RssAnon|RssShmem|VmSwap):/ { sum += $2 } END { print sum }' "/proc/$shell_pid/status")" \
		|| fail "the shell stopped"
	files="$(ls "/proc/$shell_pid/fd" | wc -l)"
	printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$memory" "$files" >>"$SAMPLES"
}

# A command to the shell has to work: a load that did nothing would pass.
tell() { "$SHELL_BIN" "$@" >/dev/null 2>&1 || fail "the shell refused: $*"; }

load_popups() {
	local i
	for i in $(seq 30); do
		busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications \
			org.freedesktop.Notifications Notify susssasa\{sv\}i \
			"probe" 0 "" "load $i" "body of load notification $i" 0 0 1500 >/dev/null \
			|| fail "a notification was refused"
		sleep 0.25
	done
	for i in $(seq 6); do
		tell msg updates
		sleep 0.7
	done
}

load_panels() {
	local i
	for i in $(seq 16); do
		tell msg settings
		sleep 0.5
	done
	for i in $(seq 4); do
		tell msg launcher
		sleep 2
	done
}

# Settings opens on the Bar page and then remembers its page, so one real
# click on Wallpapers covers every later open. It sits at 376,296 on a
# 1280x720 output.
open_wallpapers_page() {
	local x y width height outputs
	outputs="$(swaymsg -t get_outputs -r)"
	width="$(jq '[.[].rect | .x + .width] | max' <<<"$outputs")"
	height="$(jq '[.[].rect | .y + .height] | max' <<<"$outputs")"
	mkfifo "$XDG_RUNTIME_DIR/pointer"
	python3 -I "$here/virtual-pointer.py" "$width" "$height" <"$XDG_RUNTIME_DIR/pointer" &
	exec 9>"$XDG_RUNTIME_DIR/pointer"
	tell msg settings
	sleep 2
	while read -r x y; do
		printf 'move %d %d\n' $((x + 376)) $((y + 296)) >&9
		sleep 0.5
		echo down >&9
		sleep 0.1
		echo up >&9
		sleep 1
		grep -q 'settings page: Wallpapers' "$LOG" && break
	done < <(jq -r '.[].rect | "\(.x) \(.y)"' <<<"$outputs")
	exec 9>&-
	grep -q 'settings page: Wallpapers' "$LOG" || fail "the click missed Wallpapers in the menu"
	tell msg settings
}

load_wallpapers() {
	local i
	[ -e "$XDG_RUNTIME_DIR/pointer" ] || open_wallpapers_page
	for i in 1 2; do
		tell msg settings
		sleep 6
		tell msg settings
		sleep 1
	done
}

load_widgets() {
	local tray_pid
	mkdir -p "$widgets/fast" "$widgets/rich"
	printf '%s\n' '#!/bin/sh' 'echo "{\"text\": \"rich\", \"tooltip\": \"probe\", \"class\": \"probe\"}"' \
		'echo run >>/tmp/widget-runs' >"$widgets/rich/rich.sh"
	chmod +x "$widgets/rich/rich.sh"
	printf '%s' '<svg viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><circle cx="12" cy="12" r="8" fill="currentColor"/></svg>' \
		>"$widgets/rich/rich.svg"
	printf '%s\n' 'command = "date +%H:%M:%S"' 'interval = 1' >"$widgets/fast/widget.toml"
	printf '%s\n' 'label = "Rich"' 'icon = "rich.svg"' 'interval = 1' 'source = "rich.sh"' >"$widgets/rich/widget.toml"
	: >/tmp/widget-runs
	"$FAKE_TRAY_BIN" >/tmp/fake-tray.log 2>&1 &
	tray_pid=$!
	sleep 20
	kill "$tray_pid" 2>/dev/null || fail "the tray item stopped early"
	grep -q 'registered' /tmp/fake-tray.log || fail "the tray refused the item"
	[ "$(wc -l </tmp/widget-runs)" -ge 5 ] || fail "the widget did not run"
	rm -rf "$widgets/fast" "$widgets/rich"
}

load_outputs() {
	local i name before seen
	seen="$(grep -c 'surfaces: bar opened' "$LOG")"
	for i in $(seq 6); do
		before="$(swaymsg -t get_outputs -r | jq -c '[.[].name]')"
		swaymsg create_output >/dev/null
		sleep 2.5
		# only the new one: the first keeps its bar throughout
		for name in $(swaymsg -t get_outputs -r | jq -r --argjson before "$before" '.[].name | select(IN($before[]) | not)'); do
			swaymsg output "$name" unplug >/dev/null
		done
		sleep 0.5
	done
	[ "$(grep -c 'surfaces: bar opened' "$LOG")" -ge $((seen + 6)) ] || fail "the shell missed a display"
}

rm -f "$SAMPLES"
echo "parts: $parts, $ROUNDS rounds each"
for part in $parts; do
	for round in $(seq "$ROUNDS"); do
		"load_$part"
		# past one of the shell's 30 second trims
		sleep 33
		for _ in 1 2 3 4 5; do
			sample "$part" "$round"
			sleep 0.5
		done
	done
done
kill -0 "$shell_pid" 2>/dev/null || fail "the shell stopped"
kill "$shell_pid"
! grep -q 'panicked' "$LOG" || fail "the shell panicked"

# shellcheck disable=SC2086 # one argument for each part
python3 -I "$here/memory-probe-judge.py" "$SAMPLES" "$ROUNDS" $parts

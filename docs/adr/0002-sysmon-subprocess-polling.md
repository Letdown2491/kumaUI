# ADR-0002: System monitors poll via subprocesses; D-Bus adapter comes later

Status: accepted (2026-10-01)

## Context

The System monitors module needs battery, volume, bluetooth, network, and
recording state. The canonical sources are D-Bus services (UPower, BlueZ,
NetworkManager, PipeWire), but wiring zbus connections, signal subscriptions,
and property caching is a large chunk of work with real failure modes in a
minimal session.

Spawning `wpctl`, `nmcli`, and `bluetoothctl` every 2s is crude but simple,
read-only, and failure-tolerant (a missing binary hides the widget).

## Decision

Poll subprocesses/procfs on a 2s tick. The parse logic is extracted as pure
functions (unit-tested) separate from the process spawns.

## Consequences

- Three to five short-lived processes every 2s while the shell runs. Fine for
  now; measure before "optimizing".
- Cadence update 2026-10-02: the audio/brightness trio rides a 500ms fast
  pass (a changed widget and the OSD should not wait 2s); everything else
  keeps the 2s full pass. ADR-0009 has the confirm gate that keeps the
  faster poll honest.
- Cadence update 2026-10-23: the fast pass's reads (wpctl, the recording
  /proc walk) run on the background executor, so a wedged PipeWire costs
  a poll tick and not the paint; the state seam is unchanged.
- Update 2026-10-23, the network slice: it no longer polls (the watcher
  `nm.rs` arrived with #88; this note catches the ADR up). It listens once
  on NetworkManager's service-wide signal stream and recomputes the state
  per burst, folded into a single read per quiet window; the nmcli poll
  stands down while the watcher is healthy and remains the fallback plus
  the Wi-Fi panel's scan seam. The Bluetooth slice still polls
  (`bluetoothctl` per device); its per-device `info` spawns stay a known
  cost, skipped-for-unpaired risks panel correctness.
- Update 2026-11-29, the audio slice: it no longer polls while events
  arrive. `audio_events.rs` subscribes to the PulseAudio socket
  (pipewire-pulse) and passes on hints; `wpctl` still does the reads, for
  2 seconds after each hint and on a 30s check (5s while the sink or the
  source has no reading). Without the socket the 500ms poll takes over.
  Brightness (sysfs, no process) keeps 500ms in a pass of its own, and the
  recorder scan runs every 2s, or every 1s while one is recording.
- Update 2026-11-30, the sound devices: while quick settings is open, it no
  longer lists them every 2s (#166). The same socket says when a device
  comes or goes or the default changes, but a volume change does not count.
  `wpctl` reads the list 250ms after such a hint and once more 2s after that.
  It also reads the list on opening, after each choice, 2s after a read that
  failed or could not be used, and on a 30s check. Without the socket, the 2s
  poll takes over.
- Update 2026-11-29, the battery notifier: its `udevadm monitor` is gone.
  `uevent.rs` listens to the kernel's uevents on a netlink socket.
- Update 2026-11-29, the Bluetooth slice: it no longer polls, and the
  earlier note about its per-device `info` spawns no longer holds.
  `bluez.rs` takes any BlueZ signal as a reason to look, settles for
  250ms, and reads the whole state in one GetManagedObjects call. There is
  no poll to fall back on: when the watch fails, the state is unknown until
  it reconnects. Signals and calls use separate connections, because zbus
  stops reading a connection while one of its signal queues is full, and a
  discovery burst could then block the reply a read is waiting for. The
  acts stay on `bluetoothctl` and ask for a read as they finish.
- Update 2026-11-29, the power profile slice: `powerprofilesctl` is gone.
  `power_profiles.rs` reads power-profiles-daemon's ActiveProfile property
  on its change signal, and on its name appearing or leaving the bus, and
  a switch sets that property. There is no gate and no poll to fall back
  on: when the watch fails, the state is unknown until it reconnects. Only
  the shell's first read may start the daemon, so reads never restart one
  that was stopped. A switch still can, as the command did.
- Update 2026-11-29, the media slice: the shell no longer runs `playerctl`.
  `media.rs` reads every player over MPRIS when one changes status or
  track, opens, or closes. A player that changes without signalling is
  only seen at the next read. It has no gate: the media keys need to
  know which player was used last, widget or not. The CLI hands its
  media verbs to the shell for the same reason, and calls a player
  itself only when no shell takes them. Players do not signal their
  position, so the media panel reads it once a second while it is open.
- When the notification daemon and system tray arrive (they need zbus
  anyway), revisit this ADR: the poll readers sit behind an adapter seam
  (`sysmon.rs` readers), so a D-Bus adapter replaces the subprocess adapter
  without touching the bar.

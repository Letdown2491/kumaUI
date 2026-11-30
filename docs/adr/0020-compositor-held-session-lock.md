# ADR-0020: The compositor holds the session lock

Status: accepted (2026-11-30)

## Context

The lock screen was a layer-shell surface on the overlay layer with
exclusive keyboard. The compositor did not know the session was locked,
so nothing but stacking order protected it. All of these were reproduced
on sway:

- A panel opened over it. `kuma-shell msg launcher-toggle`, which a
  compositor shortcut can run, opened the launcher, and Enter started an
  app with no password.
- It went away with the shell. After a crash, `Restart=always` started a
  shell that was not locked.
- A display connected while locked got a bar and no lock.

niri's `allow-when-locked` shows the same gap: niri only blocks other
shortcuts during a session lock, and there was none.

## Decision

Lock with ext-session-lock-v1, through a gpui patch (VENDORED.md).

- gpui owns the lock object and the rules that are fatal to break: no
  commit before the first configure, only the configured size, one
  surface per output for as long as the lock lasts, and no unlock before
  `locked`. It closes a lock surface when its output goes, because the
  protocol has no event for that.
- `lock.rs` owns the rest. An unlock that comes before `locked` waits for
  it, and a lock that follows cancels it. logind's Lock and Unlock arrive
  on one stream, so they keep their order.
- `lock_record.rs` writes `$XDG_RUNTIME_DIR/kuma-shell.locked` before
  locking and removes it after unlocking. A new shell that finds it locks
  again, which takes over the lock the last one left. The record names
  the compositor's socket, so one from another session is ignored. When
  in doubt, it locks: that costs a password, not access.
- If there is no such protocol, or the lock is refused (another locker
  holds it), the old overlay surfaces are used and an error is logged. A
  weaker lock is better than none. A new shell locks again here too.
- Panels do not open while locked, whatever holds the lock.

## Consequences

- If the shell stops while locked, the compositor hides everything (sway
  shows red) until the new shell's lock screen is up.
- If the record is lost too, the session stays locked with no password
  field. `loginctl lock-session` from another terminal (a VT or SSH)
  brings the lock screen back.
- Nothing else the shell draws shows while locked, including
  notifications and the volume and brightness messages. The keys a
  compositor allows while locked still work.
- Tested on sway. niri cannot run in the test container.

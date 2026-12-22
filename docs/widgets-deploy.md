# Widgets in kumaOS

How kumaOS can include bar widgets, and what the Kuma Updates widget needs
from it. To write a widget, see [widgets.md](widgets.md).

## Widgets that come with the system

kumaOS can put widgets in `/usr/share/kuma-shell/widgets/`, with one
directory for each. Copy the whole directory, because `widget.toml` refers
to the other files in it. kumaUI does not supply any at the moment.

Users find these widgets on the Widgets page in Settings, under Available
to install. Install copies one to `~/.config/kuma-shell/widgets/`.

System updates change the widgets in `/usr`, but never a user's copy. The
user's copy is used if both exist. To get a newer version, the user deletes
their copy, installs the widget again, and adds it back to the bar.

## Kuma Updates

This widget is part of the shell. It appears only if the `kuma` command is
available.

**Checking:** at startup and every 4 hours, the shell runs `kuma upgrade --check --json` for kumaOS releases and `kuma update --check --json` for Fedora updates. Neither should need a password, and neither changes anything. The widget shows how many packages have updates, and is highlighted if a new release is out or any updates are for security. On a computer that builds its own system, kuma reports the release status as `unknown` because it can't compare the images; when it still names both versions, the shell compares them. When kuma says the computer has no published release to follow (no desktop), the panel shows Fedora updates alone. With the same checks, the shell asks fwupd over D-Bus (`org.freedesktop.fwupd`) for its updatable devices and their upgrades, and counts them in the widget.

**Installing:** the panel has a button for each. Install runs `/usr/bin/pkexec /usr/bin/kuma upgrade --yes --json`, and Update runs `/usr/bin/pkexec /usr/bin/kuma update --yes --json`. Both are named by their full paths, so a program of the same name earlier in PATH never runs as root. The shell's password prompt asks for a password, and the panel shows the progress. On a computer that uses the published image, Update first warns that the build moves the computer off it. The panel offers Restart now only when kuma's closing document says `staged: true`. When kuma fails, the panel shows the `error` from its document. A firmware Install, after a warning that firmware can't be rolled back, runs `/usr/bin/pkexec /usr/bin/fwupdmgr update <device-id> --json --no-reboot-check --no-unreported-check --no-metadata-check`, one device at a time; a failure shows fwupd's own message. The shell never stops an install. After an hour (45 minutes for firmware), the panel says it is taking much longer than expected.

kumaOS needs to provide three things (and fwupd, which it ships, for the firmware section):

- A polkit rule that lets `kuma update` and `kuma upgrade` run as root after asking for a password. pkexec's default rule is enough. A `com.kuma.update` action would also allow a clearer message.
- `kuma update` has to use the same system settings as root as it does for the check (`source: machine`).
- `kuma upgrade --check` has to work without a password and without a terminal. kumaOS does this since 45.10.0 ([kumaOS#150](https://github.com/Letdown2491/kumaOS/issues/150)). Before that it ran `sudo bootc status`, which failed on a computer where `sudo` asks for a password. With no terminal, a plain `sudo` would also count as a failed login with faillock, so the shell still runs both checks with a stand-in `sudo` first on PATH that adds `-n` and never asks. It lives in `$XDG_RUNTIME_DIR/kuma-shell/never-asks/`.

## What the shell reads from kuma, and since when

kumaOS tests every field below, and [its contract](https://github.com/Letdown2491/kumaOS/blob/main/docs/contract.md) promises not to remove them ([kumaOS#166](https://github.com/Letdown2491/kumaOS/issues/166)). The release next to each one is the oldest kumaOS that has it, so it is also the oldest kumaOS that part of the shell works on.

| What the shell reads | From | Since kumaOS |
|---|---|---|
| `updates.checked`, `updates.error`, `updates.moved` (`name`, `from`, `to`, `severity`), `updates.security` | `kuma update --check --json` | 0.5.0 |
| `ok`, `error`, and `staged` in the closing document | `kuma update --yes --json`, `kuma upgrade --yes --json` | 44.0.0 |
| `lane`, `status`, `running.version`, `release.version` | `kuma upgrade --check --json` | 44.10.0 |
| `version` when `staged` is true | `kuma upgrade --yes --json` | 44.10.0 |
| Working with no password and no terminal | `kuma upgrade --check --json` | 45.10.0 |
| `{"progress": "..."}` lines on stderr | `kuma update --yes --json`, `kuma upgrade --yes --json` | 45.11.0 |
| Exit code zero exactly when `ok` is true | every `--json` command of `kuma` and `kuma-nostr` | 45.13.0 |
| The signer's documents: prompts, apps, log, status, `bunker` and the destroy dry run | `kuma-nostr ... --json` | 44.4.0 |

Before 45.13.0 only the document was promised, not the exit code.

Since kumaOS 45.16.0, the shell also reads `waiting` from `kuma update --check --json`: each entry's `setting` and `wants`, even when `checked` is false. Without it, the panel shows no waiting settings, as with older kumaOS.

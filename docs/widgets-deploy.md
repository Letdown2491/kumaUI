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

**Checking:** the shell runs `kuma update --check --json` at startup and
every 4 hours. This does not need a password and does not change anything.
The widget shows how many packages have updates, and is highlighted if any
are security updates. The highlight goes away when the updates are ready.

**Installing:** Update now in the panel runs
`pkexec kuma update --yes --json`. The shell's password prompt asks for a
password, and the panel shows the progress. When the updates are ready, it
offers Restart now.

kumaOS needs to provide two things:

- A polkit rule that lets `kuma update` run as root after asking for a
  password. pkexec's default rule is enough. A `com.kuma.update` action
  would also allow a clearer message.
- `kuma update` has to use the same system settings as root as it does for
  the check (`source: machine`).

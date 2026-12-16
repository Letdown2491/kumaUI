# What 1.0 promises

From kumaUI 1.0, the parts of kumaUI that people and other programs rely on keep working until 2.0. New things can be added in any 1.x release, but nothing listed here is removed or given another meaning. When a name has to change, the old one keeps working until 2.0.

kumaUI follows kumaOS 45.17.0 and later. Other systems can [build it](../README.md#build-and-install), but that is best effort. Only the newest release gets fixes. The apps are in English only for now.

## What is promised

- **Settings and saved files.** [Settings and saved-state files](file-formats.md) lists each file and what happens with settings an older or newer version doesn't know. That page also promises the shared colors file.
- **Bar widgets.** The `widget.toml` manifest and what a widget's script prints, as [Writing bar widgets](widgets.md) describes them. The rules are the same as for the saved files: a setting this version doesn't know is ignored.
- **`kuma-shell msg` commands,** listed below.
- **The apps' arguments, program names, desktop files, and app IDs,** listed below.

## kuma-shell msg

These command lines keep working, with the meaning the [README](../README.md#keyboard-shortcuts) gives them. `[page]` in `settings [page]` is one of `bar`, `widgets`, `dock`, `displays`, `idle`, `wallpapers`, and `about`. A test reads this list, so a command can't be dropped by accident.

```promised-commands
kuma-shell msg launcher
kuma-shell msg quick-settings
kuma-shell msg keep-awake
kuma-shell msg settings
kuma-shell msg settings bar
kuma-shell msg settings widgets
kuma-shell msg settings dock
kuma-shell msg settings displays
kuma-shell msg settings idle
kuma-shell msg settings wallpapers
kuma-shell msg settings about
kuma-shell msg updates
kuma-shell msg nostr
kuma-shell msg nostr nostrconnect://example
kuma-shell msg notifications
kuma-shell msg do-not-disturb
kuma-shell msg notify Title The message
kuma-shell msg notify The-message-alone
kuma-shell msg switcher
kuma-shell msg switcher next
kuma-shell msg switcher previous
kuma-shell msg switcher windows
kuma-shell msg volume-up
kuma-shell msg volume-down
kuma-shell msg volume-mute
kuma-shell msg mic-mute
kuma-shell msg brightness-up
kuma-shell msg brightness-up 10
kuma-shell msg brightness-down
kuma-shell msg brightness-down 10
kuma-shell msg media play-pause
kuma-shell msg media stop
kuma-shell msg media next
kuma-shell msg media previous
kuma-shell msg workspace 1
kuma-shell msg layout next
kuma-shell msg layout previous
kuma-shell msg layout 1
kuma-shell --version
```

Workspaces and keyboard layouts both count from 1. Before 1.0, `layout` counted from 0.

### Older names

These still work, but are not documented anywhere else and go away in 2.0. Use the names above instead.

| Older form | Use instead |
|---|---|
| `kuma-shell <command>`, without `msg` | `kuma-shell msg <command>` |
| `launcher-toggle` | `launcher` |
| `notifications-dnd` | `do-not-disturb` |
| `mute` | `volume-mute` |
| `media toggle` | `media play-pause` |
| `media prev`, `layout prev`, `switcher back` | `previous` |
| `-V`, `version` | `--version` |

The shell still writes `switcher back` into niri's `local.kdl` for Alt+Shift+Tab, so the binding keeps working if you go back to an older version.

## Programs, arguments, and names

| Program | Arguments | Desktop file | App ID |
|---|---|---|---|
| `kuma-shell` | None to run the shell, or `msg <command>` | None | None: the shell has no windows, only layer surfaces, whose names are not promised |
| `kuma-files` (Koguma) | An optional folder, file, or `file://` URI. A folder opens in Koguma, a file in its viewer, and nothing reopens the last tabs. | `kuma-files.desktop` | `kuma-files` |
| `kuma-term` (Higuma) | `-e <command> [arguments...]` runs a command instead of your shell. Everything after `-e` belongs to the command. | `kuma-term.desktop` | `kuma-term` |
| `kuma-monitor` (Kamuy) | None | `kuma-monitor.desktop` | `kuma-monitor` |
| `kuma-greeter` | None. greetd starts it inside niri ([Login screen setup](greeter-deploy.md)). | None | `kuma-greeter` |

Every program also takes `--version`, which prints its name, version, and commit, and needs no session. The icons have the same names as the desktop files, without `.desktop`.

## Not promised

These can change in any release:

- **Environment variables,** such as `KUMA_TERM_FONT_PT`, `KUMA_TERM_OPACITY`, and `KOGUMA_NO_HWACCEL`. They are for testing and debugging. Settings belong in the files above.
- **The sockets:** the one `kuma-shell msg` talks to, and the one an app uses to hand a second launch to the first. The commands and arguments are the way in.
- **The shell's layer surface names** (namespaces), which niri's `layer-rule` can match.
- **Log messages,** and the arguments that only kumaUI's own programs and tests use, such as `kuma-greeter --headless`.
- **kuma-platform,** the library the apps share. It is not for other programs, and stays at 0.x.
- **What the shell needs from kumaOS.** [Widgets in kumaOS](widgets-deploy.md#what-the-shell-reads-from-kuma-and-since-when) lists it, and kumaOS's own contract covers that side.

## Changing what is promised

Adding is always fine. To rename something, add the new name and keep reading the old one, then list the old one under Older names. Removing anything listed here waits for 2.0. [Settings and saved-state files](file-formats.md#changing-a-format) has the rules for files.

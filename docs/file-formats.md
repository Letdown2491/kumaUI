# Settings and saved-state files

These are the files kumaUI keeps in your home folder, and what you can rely on when you update, go back to an older version, or edit one by hand. They are one part of [what 1.0 promises](compatibility.md).

## What we promise

From 1.0 on:

- **Files keep working.** A newer version reads what an older one saved. A setting is never removed, renamed, or given another meaning unless the old one is still read.
- **Going back is safe.** A version that finds a setting or choice it doesn't know ignores it, uses the default for that setting only, and leaves it in the file. When you update again, it is still there.
- **A broken file is never silently lost.** What happens instead is listed for each file below.

Going back has limits. You need to go back to a version that has these rules: the apps released with kumaUI 0.18.0, or any later ones. kuma-shell 0.15.0 to 0.17.0 also keep settings they don't know in `config.toml`, but remove widgets they don't know. Lists are saved whole, so if you change a list in the older version, such as the widgets on one side of the bar, anything in that list the older version didn't know is lost.

## The files

`~/.config` and `~/.local/state` follow `XDG_CONFIG_HOME` and `XDG_STATE_HOME`. Apart from Higuma's settings and `widget.toml`, the apps write these themselves. They write a new file and swap it in, so a crash never leaves half a file. All of them are optional.

| File | What it holds | Edit by hand? |
|---|---|---|
| `~/.config/kuma-shell/config.toml` | Shell settings | Yes |
| `~/.config/kuma-shell/widgets/<name>/widget.toml` | A bar widget of your own | Yes |
| `~/.config/kuma-term/kuma-term.conf` | Higuma's settings | Yes, it is the only way |
| `~/.config/niri/local.kdl` | Display settings and workspace names | No |
| `~/.config/kuma-files/state` | Koguma's tabs and view | Not needed |
| `~/.config/kuma-monitor/state` | Kamuy's view | Not needed |
| `~/.config/kuma-shell/updates-state.toml` | An update waiting for a restart | No |
| `~/.local/state/kuma-shell/usage.json` | How often you open each app | No |

### config.toml

A TOML file with the sections `bar`, `background`, `theme`, `night_light`, `notifications`, `dock`, `launcher`, `idle`, `clock`, `sysinfo`, `weather`, and `workspaces`. [This sample](../kuma-shell/testdata/config-v0.19.0.toml) has every setting in 0.19.0, including the workspace each app opens on (`dock.workspaces`) and the workspaces' icons.

- **Missing setting:** the default is used.
- **Unknown setting or choice:** ignored, and kept in the file.
- **Unknown widget:** it doesn't show on the bar, but keeps its place until you remove it on the Widgets page.
- **Wrong kind of value, or not valid TOML:** at startup, the shell copies the file to `config.toml.invalid-<time>` and uses the defaults. If the shell is already running, it keeps its current settings.

Comments are lost the next time the shell saves.

### widget.toml

[Writing bar widgets](widgets.md) explains the settings and what a widget's script can print, and the same promise covers both. Unknown settings are ignored. A widget with a missing or wrong setting doesn't show, and the log says why. It keeps its place on the bar, so fixing the file brings it back. The shell only reads these files, though installing a widget from Settings copies one in.

### kuma-term.conf

One setting per line: a name, a space, and a value. Lines starting with `#` are comments, and `include <file>` reads another file. Most names are the same as kitty's.

| Setting | Value |
|---|---|
| `color0` to `color15`, `foreground`, `background`, `cursor`, `cursor_text_color` | A color, such as `#89b4fa` |
| `font_family` | A font name, or `auto` |
| `font_size` | Points, from 6 to 72 |
| `font_fallbacks` | Font names with commas between them, or `none` |
| `scrollback_lines` | Up to 1000000 |
| `background_opacity`, `background_opacity_unfocused` | 0 to 1 |
| `copy_on_select` | `true` or `false` |

Unknown settings and values that make no sense are ignored. Higuma never writes this file.

### local.kdl

niri reads this file too, so it has to be valid niri settings. The shell writes one `output` block for each display you have changed, one `workspace` block for each workspace you named from the bar, and a few fixed blocks of its own. [ADR-0014](adr/0014-display-settings-local-kdl.md) has the details.

This file is the exception to the rules above. If the shell finds anything it doesn't know, it changes nothing and stops saving display settings until you take that part out. Nothing is lost, but after going back to an older version you may have to edit the file. For example, versions before 0.19.0 don't know `workspace` blocks. Put your own niri settings in another file.

### Koguma's and Kamuy's state

One `name=value` per line. The value is everything after the first `=`. Unknown names and values are kept, and lines without a `=` are dropped. A byte that isn't UTF-8, such as one from a hand edit in another encoding, reads as a replacement character, and the rest of the file is kept.

| Koguma | Value |
|---|---|
| `view` | `icons` or `list` |
| `sort`, `asc` | `name`, `size`, `modified` or `type`, and `true` or `false` |
| `hidden`, `inspector`, `inspector-bottom` | `true` or `false` |
| `inspector-lock` | `auto`, `bottom`, or `right` |
| `accent` | `auto` or a color |
| `scale` | 0.75 to 2 |
| `tab0`, `tab1`, and so on | An open folder. Only folders are saved, so numbers can be missing. Up to 32 are reopened |
| `active` | The number of the tab in front |
| `place0`, `place1`, and so on | The sidebar's order |

| Kamuy | Value |
|---|---|
| `sort`, `direction` | `cpu`, `mem`, `name` or `pid`, and `up` or `down` |
| `filter` | The text in the filter box |
| `cards` | The open cards, with commas between them: `cores`, `gpu`, `battery`, `memory`, `disks`, `drives`, `network` |
| `background` | `open` or `closed` |
| `unfolded` | One line for each app that is unfolded |

### updates-state.toml and usage.json

The shell can rebuild both, so the promise to keep unknown settings doesn't cover them. If either can't be read, it counts as empty.

- `updates-state.toml` has `staged`, `boot_id`, `job` (`fedora` or `release`), and `version`. It only matters until the next restart.
- `usage.json` has the number of times you opened each app, under `Applications`. It sets the order in the launcher.

## The shared colors

While it runs, the shell writes its colors to `$XDG_RUNTIME_DIR/kuma-shell/palette`, and any program can read them. Each line is `name=rrggbb`. The names are `panel_bg`, `surface`, `surface_hover`, `inset`, `divider`, `divider_soft`, `text`, `text_dim`, `accent`, and `accent_text`. These names will stay, and more may be added, so ignore any you don't know. The file is replaced whenever the colors change.

## Not covered

Caches, sockets, and other temporary files can change at any time. Bookmarks, recent files, and default apps follow the shared desktop standards.

## Changing a format

Add to a file, and never change what is there. A new choice for a setting is safe. If a setting has to change shape, give it a new name and keep reading the old one, as the dock did when `pinned` became `pins`. The tests load samples from earlier releases, and fail if a setting is no longer read. Samples must never hold anyone's real settings.

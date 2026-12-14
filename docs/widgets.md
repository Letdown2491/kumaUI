# Writing bar widgets

A widget is a directory. The directory holds a `widget.toml` manifest
plus whatever scripts and assets the manifest names, so the whole
widget travels as one unit: copying the directory into place is all
installing means.

## A minimal widget

The smallest widget is one file:

```
~/.config/kuma-shell/widgets/hello/
  widget.toml
```

```toml
# widget.toml
command = "echo hello"
```

That is a complete widget. The shell runs `command` on a timer and shows
its output on the bar. It finds the new directory within about a second,
with no restart. Then add the widget on the Widgets page in Settings.

## The manifest

```toml
# widget.toml
label = "Weather"
icon = "sun.svg"
interval = 60
source = "weather.sh"
click = "kuma-shell msg settings"
```

- `label`: the name the settings page shows and the tooltip falls back
  to. Defaults to the directory's name.
- `icon`: a themed icon name (resolved through the icon theme index)
  or a file in the widget directory. A name ending in a known image
  extension (`.svg`, `.png`, `.jpg`, `.jpeg`) is a file path; anything else is a
  themed name. A file-named icon the directory does not hold falls
  back to themed resolution. Optional: without it the widget renders
  text only. An SVG takes the widget's color, like the built-in icons. A
  PNG or JPG keeps its own colors.
- `interval`: seconds between runs. The default is 10, and the shortest
  is 1.
- `source`: a file in the widget directory, executed directly on the
  interval (start it with a shebang line such as `#!/bin/sh`, and make
  it executable).
- `command`: a shell line run as-is on the interval. Give exactly one
  of `source` and `command`.
- `click`: a shell line to run when the widget is clicked. It can run
  for up to 15 seconds and never holds up the bar. Optional.

The directory's name is the widget's identity. It may not name a
built-in widget (`clock` is taken), and a manifest `id` key must match
the directory name or the widget is rejected. All file paths the
manifest names must stay inside the directory.

## What to print

Plain text is a label:

```
$ ./weather.sh
72 F, partly sunny
```

To add a tooltip, print JSON. It is the same format as Waybar's custom
modules, so scripts written for those usually work here too:

```json
{"text": "72 F", "tooltip": "Partly sunny, feels like 70", "class": "normal"}
```

- `text` is the label, `tooltip` is the hover text, `class` is
  accepted and ignored (Waybar scripts set it for CSS hooks this bar
  does not have).
- Unknown JSON fields are ignored.
- If there is no output, or `text` is empty, the widget is hidden.
- Output that starts with `{` but is not valid JSON shows as plain text.

If a script fails, takes too long, or cannot start, the last result
stays on the bar, dimmed, and the tooltip says what went wrong. A run
can take as long as its interval, but always gets at least 10 seconds
and never more than a minute. A widget never runs twice at once.

## Installing and placing

There are two ways to install a widget:

- **From Settings:** widgets that come with the system are on the Widgets
  page, under Available to install. Install copies one into
  `~/.config/kuma-shell/widgets/`.
- **By hand:** copy the widget's directory into
  `~/.config/kuma-shell/widgets/`.

To put it on the bar, choose Add in a section of the Widgets page, then
drag it where you want it. Your own widgets can always show their icon,
their text, or both.

Deleting a widget's directory while the shell is running also takes it off the bar and out of `config.toml`. A widget that can't be loaded, such as while you save a change or after a typo, keeps its place, and shows again once its `widget.toml` is right. If you install it again, add it to the bar again. If you deleted it while the shell was not running, it stays on the Widgets page until you remove it there.

## An example with JSON and an icon

```
~/.config/kuma-shell/widgets/battery-lid/
  widget.toml
  lid.sh
```

```toml
# widget.toml
label = "Lid"
icon = "battery.svg"
interval = 30
source = "lid.sh"
click = "kuma-shell msg settings"
```

```sh
#!/bin/sh
# lid.sh: prints one JSON object for the widget
case "$(cat /proc/acpi/button/lid/LID0/state 2>/dev/null)" in
*open*) echo '{"text": "lid open", "tooltip": "The lid is open.", "class": "normal"}' ;;
*closed*) echo '{"text": "lid closed", "tooltip": "The lid is closed.", "class": "urgent"}' ;;
esac
```

Make the script executable with `chmod +x lid.sh`, or the widget shows
an error.

## For kumaOS

[widgets-deploy.md](widgets-deploy.md) explains how kumaOS can include
widgets, and what Kuma Updates needs from it.

# kumaUI glossary

These are the names used in kumaUI's code, and what they mean. Use the same names in code, docs, and decision records (ADRs). Each entry says which file to start in. The reasons behind the bigger choices are in [docs/adr/](docs/adr/).

## Shell (`kuma-shell`)

Files are in `kuma-shell/src/` unless an entry says otherwise.

### The basics

- **Shell**: the whole running `kuma-shell` program: the wallpaper, bar, dock, panels, notifications, and lock screen.
- **Settings** (`settings.rs`): what the user has chosen, saved in `~/.config/kuma-shell/config.toml`. The functions that change a setting also save it and tell the rest of the shell. Code that calls them never does either itself. Saving writes only the settings that changed, and a value the shell does not know, such as one a newer version saved, falls back to its default without being lost from the file.
- **Session state** (`session.rs`): the shell's copy of the compositor's workspaces, windows, and focus. An adapter for each compositor (`niri.rs`, `sway.rs`) keeps it up to date, and the shell picks one by which IPC socket exists. One workspace is focused across all displays, and panels opened by a shortcut, such as the launcher on Mod+D, open on its display. Nothing else needs to know which compositor is running, except for features that only one has, such as display settings on niri (ADR-0012).
- **Persistent surfaces** (`surfaces.rs`): the wallpaper, bar, lock screens, and dock. `SurfaceHost` opens them on the right displays and replaces any that go missing. It follows display changes from the compositor, and checks every 2 seconds in case it missed one. The shell keeps running with no displays, and exits when its connection to the compositor breaks (ADR-0018).
- **MSG CLI** (`msg.rs`, `main.rs`): `kuma-shell msg <command>`, which sends a command to the running shell over `$XDG_RUNTIME_DIR/kuma-shell.sock`. Volume, microphone, brightness, and media commands also work without the shell. Workspace and layout commands go straight to the compositor.

### Bar and dock

- **Bar** (`bar.rs`): the strip at the top or bottom of the screen. Its window always covers the full width, and the bar is drawn inside it. That is how its size, position, and corners can change right away. `bar_fit.rs` decides what to shorten when it is crowded.
- **Widget**: one item on the bar. `WIDGETS` in `settings.rs` lists the built-in ones, and the looks (`modes`) each one offers. Most of their data comes from the session state or the system monitors.
- **Custom widget** (`widgets.rs`): a user's own widget, which is a folder with a `widget.toml` file. User widgets are in `~/.config/kuma-shell/widgets/`, and system ones are in `/usr/share/kuma-shell/widgets/`. The folder's name is the widget's ID. A user widget replaces a system one with the same name, and neither can use a built-in widget's name. Each widget runs one command at a time. If it fails, its last result stays on the bar, dimmed. Deleting a widget also takes it off the bar. [docs/widgets.md](docs/widgets.md) is the guide for writing one.
- **System widget**: CPU, memory, temperature, and disk in one widget. It redraws only when what it shows changes. `system_alert.rs` decides when a reading needs attention.
- **Media** (`media.rs`): media players, read over MPRIS when one opens, closes, or changes its track or status. The widget, media panel, and media keys all use the same player: first one chosen in the panel, then one that is playing, then the one whose status changed last. Album art (`media_art.rs`) loads only while the panel is open.
- **System tray** (`tray.rs`): the shell runs the tray service itself (`org.kde.StatusNotifierWatcher`). Apps announce most changes, and a check every 60 seconds removes items that have gone. `tray_menu.rs` shows apps' own menus using DBusMenu.
- **Dock** (`dock.rs`): pinned apps and open windows, at any edge of the screen except the bar's. `dock_layout.rs` works out its size when it is crowded.
- **Usage counts**: how many times each app has been opened, saved in `~/.local/state/kuma-shell/usage.json`. The launcher uses them to put the most-used apps first.

### Panels

- **Panel**: a window that opens from the bar. It is either joined to the bar or, with `BarConfig::attach_panels` off, a separate card. Under each panel is a **scrim**, a clear window that covers the screen and closes the panel when clicked.
- **Panel host** (`panel.rs`): opens, places, and closes panels, with `toggle_panel` and `close_panels`. Each panel gets its place and size from the host as a `PanelGeometry`. Panel windows cover the whole screen, and the panel is placed as it is drawn, so it follows the bar (ADR-0015).
- **Panel chrome**: what the host draws around every panel: its background, its padding, and the area that takes clicks. It also closes the panel on Escape. Panels draw only their own content.
- **Panel kit** (`panel_kit.rs`): shared parts for panels. In a panel with tabs, `tabbed_pane` puts the header above the content, `rail_tab` is an icon with a tooltip, and `setting_row` is one row of settings. Settings uses a menu of named pages instead of icons.
- **Keyboard** (`keys.rs`): keyboard movement in every panel but the launcher. Tab follows the order of the controls. The arrows go to the nearest control on screen, from where gpui last drew each one (`Window::tab_stop_bounds`, one of our gpui patches). `key_stop()` lets the keyboard reach a control and draws its outline. `Follow` scrolls a list to the chosen control. `panel_focus` gives every panel focus, so that it can receive keys. Clicking never moves this focus.
- **Quick settings** (`quick_panel.rs`): switches, sliders, the power profile, the battery, and the power options. Its Wi-Fi and Bluetooth pages are the same views as their own panels (`embedded`). Sound devices (`audio_devices.rs`), night light (`night_options.rs`), and Do Not Disturb (`dnd_options.rs`) have pages here too. Log out, restart, and shut down ask first. Their buttons are placed so that a double click cannot confirm.
- **Launcher** (`launcher.rs`): the app search, with the most-used apps first. It also finds settings, from a list in `settings_search.rs` of what each is called, where it is, and other words for it. A test fails if a name there no longer matches a control, but a new setting has to be added by hand.
- **App switcher** (`switcher.rs`): Alt+Tab. It groups the session mirror's windows by app, most recently focused first, and opens a full-screen card with the keyboard. niri sends each key press as `kuma-shell msg switcher`, from binds the shell keeps in `local.kdl` with niri's own switcher off. Letting go of Alt focuses the selected window. A tap so quick that Alt is up before the card has the keyboard switches as soon as it has it.
- **OSD** (`osd.rs`): the short message under the bar when the volume, microphone, brightness, power profile, or Do Not Disturb changes. Its content is given to it, and it never reads the system monitors as it draws (ADR-0010).

### System information

- **System monitors** (`sysmon.rs`): the latest readings for the battery, sound, brightness, CPU, network, and so on. A reading with no other use stops when no widget or open panel needs it (`pass_gates`). Slow reads happen in the background.
  - **Sound:** PulseAudio's socket says when something may have changed (`audio_events.rs`), and `wpctl` then reads it. Without the socket, the shell checks every half second. While quick settings is open, its device list is read when a device comes or goes or another one is chosen, and every 30 seconds in case an event was missed. Without the socket, it is read every 2 seconds.
  - **Brightness:** read every half second from sysfs. External monitors use DDC (`ddc.rs`), and their changes wait in a separate queue, so a slow monitor cannot delay the volume.
  - **Network** (`nm.rs`): follows NetworkManager's D-Bus signals. If it cannot, the shell uses `nmcli`, which also runs the Wi-Fi panel's scans.
  - **Bluetooth** (`bluez.rs`): reads BlueZ over D-Bus when it changes. `bluetoothctl` makes the changes.
  - **Power profile** (`power_profiles.rs`): read and changed over power-profiles-daemon's D-Bus interface.
- **Sound and brightness changes**: always go through the request functions in `sysmon.rs`, such as `request_volume`. Nothing else writes the readings. A change made outside the shell has to appear in two reads before it counts. Mute requests say whether to mute or unmute, and a repeat within 150 ms is ignored, because some laptops' mute keys fire twice (ADR-0009).
- **Display settings** (`displays.rs`): the Displays page, which works on niri. Changes apply right away, and only what the user chose is saved, in `~/.config/niri/local.kdl`. A change that could make a screen unusable is saved only if the user keeps it within 15 seconds. Otherwise, or if the screen locks, it is undone. `display_trial.rs` makes and undoes the change, `display_reset.rs` does the same for a display's Reset, and `display_prompt.rs` asks, even if Settings closes. Other display changes wait until it is settled. The file also carries the kuma-term window rule and the switcher's keys. The shell always rewrites that whole file. If it cannot read the file, it stops saving until the file is fixed. Changes still apply, but are not kept (ADR-0014).
- **Idle watcher** (`idle.rs`): locks the screen and turns displays off after the times set on the Idle page. The two times are independent. Changing them starts a new watcher, and anything an older one sent is ignored. **Keep awake** (`keep_awake.rs`) pauses both without changing the settings. When it ends, they start again from zero, even if nobody is there. Its time limit includes time asleep. Locking the screen turns it off, it starts off whenever the shell does, and it does not prevent sleep. It uses `ext-idle-notify-v1` on its own Wayland connection.
- **Night light** (`night_light.rs`): warms the display's colors, using `wlr-gamma-control-unstable-v1` on its own Wayland connection. It keeps that connection when settings change, because reconnecting makes the screen flicker on niri. Its thread sleeps until a setting changes, Wayland sends an event, a schedule needs checking, or it is time to try again. It can follow a fixed schedule, but not sunrise and sunset. The same start and end time means all day.
- **Kuma Updates** (`updates.rs`, `updates_panel.rs`): the update widget and panel, only on systems with the `kuma` command. It checks at startup and every 4 hours, without a password: `kuma upgrade --check --json` for kumaOS releases and `kuma update --check --json` for Fedora updates. Each has its own button, `pkexec kuma upgrade --yes --json` and `pkexec kuma update --yes --json`, which ask for a password. On the published image (kuma's `fetch` lane), or when kuma hasn't said, the panel warns before Fedora updates, since building them moves the computer off the published image. A restart is offered only when kuma's document says something was staged. The shell remembers what was staged until the computer restarts, even if the shell itself restarts first. Errors show kuma's own message from its `{"ok": false, "error": ...}` document. The checks run with a stand-in `sudo` that adds `-n`, so a check can never ask for a password or count as a failed login ([kumaOS#150](https://github.com/Letdown2491/kumaOS/issues/150)). Firmware (`firmware.rs`) is read from fwupd over D-Bus with the same checks: each updatable device and the newest release fwupd offers for it, plus whether the metadata is stale. An install runs `pkexec fwupdmgr update <device> --json --no-reboot-check --no-unreported-check --no-metadata-check` for one device at a time, with fwupd's `Percentage` read over D-Bus for the progress. A restart is offered when the device needs one, which fwupd's `needs-reboot` update state also remembers across shell restarts. The section hides where fwupd can update no device.

### Passwords and locking

- **Lock screen** (`lock.rs`): covers every display and shares one password field between them. It starts on logind's `Lock` signal, after the idle time, or before sleep, and panels do not open while it is up. The compositor holds the lock (`ext-session-lock-v1`), so it continues if the shell stops. The next shell takes it over, using the **lock record** (`lock_record.rs`). Without that protocol, the lock screen uses ordinary windows on top of the others (ADR-0020). The password field takes the character that was typed, never the name of the key (ADR-0007).
- **PAM service chain**: the PAM services that can check a typed password on the lock screen: `kuma-lock`, then `swaylock`, then `vlock`. The first one installed is used. Missing ones have to be skipped, because PAM gives the same answer for a missing service as for a wrong password. If the system has `password-auth`, the shell uses that for the check, so a password never waits for the fingerprint reader (ADR-0008, ADR-0019).
- **Fingerprint auth** (`fingerprint.rs`): fingerprints for the lock screen, password prompts, and login screen. On the lock screen and in password prompts, the fingerprint check is separate from the password check, and typing a password stops it. The lock screen uses `kuma-lock-touch` for it. If that is missing or has no auth rules, it uses `fingerprint-auth`. A file in `/etc/pam.d` hides one with the same name in `/usr/lib/pam.d`, even when it is empty. Each check waits until the shell has finished with the reader (`ReaderUse`). On the lock screen, each check runs in a helper process (`touch_check.rs`), because pam_fprintd leaves a file open every time, and unlocking ends it. There, checks that fail before asking for a finger wait longer each time: 5, 10, 30, then 60 seconds (ADR-0019).
- **Polkit agent** (`polkit.rs`): shows the system's password prompts. The fingerprint check starts when a prompt opens, and starts again if the account changes. It starts only if the `polkit-1` PAM rules use pam_fprintd. It tries again only if PAM asked for a finger and then for nothing else. Any other failure stops fingerprint checks for that prompt, but passwords still work. An empty password is never sent: if PAM asks for the password during a fingerprint check, the prompt waits for it to be typed and sends it in the same check (ADR-0019). Closing the prompt stops the check. The password field and its messages are shared with the lock screen (`auth_ui.rs`).
- **Greeter** (`greeter.rs`, `bin/kuma-greeter.rs`): the login screen, which greetd starts inside a small niri session. It uses the default wallpaper and theme, as it has no settings of its own. Pressing Enter with an empty password tries a fingerprint for the username that was typed. If PAM asks for a finger before a typed password, the screen says so and waits for the reader to finish. [docs/greeter-deploy.md](docs/greeter-deploy.md) explains how it is set up.

### Memory

- **Image registry** (`imaging.rs`): shares decoded icons. `resolve` returns the same image each time, so it only takes up space on the GPU once. `release` frees that space when the image is no longer needed. Full-size images, such as wallpapers, use `decode_file` instead (ADR-0016).
- **Memory return**: how the shell keeps its memory use low over days of use. Notification images leave the GPU with their last notification (`drop_images`). Every 30 seconds, `malloc_trim` gives unused memory back to the system. The shell also limits glibc to two memory arenas (ADR-0011). `scripts/memory-probe.sh` measures all of this.

## Shared code

- **Vendored gpui**: the UI framework, downloaded at a fixed version into `vendor/zed` with kumaUI's changes added. The version on crates.io does not support layer-shell ([VENDORED.md](VENDORED.md)).
- **kuma-platform**: code shared by the apps, such as version numbers, wallpaper colors, niri requests, and the title bar. Code moves here once a second app needs it. Each app says what it is, and kuma-platform handles how it works (ADR-0017).
- **Palette**: the colors the shell shares with the other apps, in `$XDG_RUNTIME_DIR/kuma-shell/palette`. `kuma_platform::palette` reads the file, and each app decides where to use the colors. If the file is missing, the apps use their built-in colors.
- **Activation socket**: how Koguma and Kamuy stay to one running copy. A second launch passes its request to the first, such as Koguma's folder, and exits. Koguma's socket is `$XDG_RUNTIME_DIR/kuma-files.sock`.

## Koguma (`kuma-files`)

Most of it is the file browser: `kuma-files/src/browser.rs` holds its state and the code that ties it together, and each area (operations, places, Quick Look, menus, keys, drawing and so on) has its own module in `kuma-files/src/browser/`. It follows common Linux standards, and anything specific to kumaOS is optional (ADR-0013).

- **Source**: what a tab shows: a folder, the trash, or recent files.
- **Op queue**: runs file operations one at a time. It records how to undo them, counts the bytes copied, and can stop between files or partway through a copy. It uses `std::fs` and the `trash` crate, with no file-system code of its own.
- **State file**: `~/.config/kuma-files/state`, which has the open tabs, the order of places, the accent color, and the details pane's position. Starting Koguma without a folder restores them. It saves shortly after a change, so a crash can lose the newest one.
- **Places**: the sidebar. Home, Recent, and Trash are at the top, followed by Places, Network, and Removable. It checks for changes every 2 seconds, and redraws only if something changed.
- **Connect dialog**: runs `gio mount` and shows its questions, such as for a password or a server's key. The password is never part of the address, because other users could see it in the list of running processes.
- **Disconnect and reconnect**: `gio mount -u` disconnects network shares and ejects drives. Koguma leaves the folder first, so it is not in use. Choosing a disconnected network bookmark opens the connect dialog with its address filled in.
- **Text inputs** (`input.rs`): all single-line text fields use `input::Field`, so selecting and pasting work the same way everywhere.
- **Filter and search**: typing filters the folder, and a search of its subfolders starts after a short pause. The search goes up to 6 folders deep, checks up to 4,000 items, and keeps up to 200 matches. Searching inside files reads the first 1 MiB of each. Results from an older search are ignored.
- **Video** (`video.rs`): everything that uses FFmpeg. `open_input` is the only function that opens files. It limits containers and decoders to a fixed list before FFmpeg reads a file's header. FFmpeg is optional when building Koguma (the `video` feature).

## Higuma (`kuma-term`)

- **Engine** (`term.rs`): runs the shell or program, and tracks what is on the screen using `alacritty_terminal`. The view (`view.rs`) draws snapshots of it.
- **Tap** (`term-tap/`): reads shell integration messages from the program's output, such as where each prompt starts, the current folder, a program's status, and notifications.
- **File links** (`links.rs`): what Ctrl+click does with a `file://` link a program printed. A folder opens in Koguma and a plain file in its default app. A link to another host, an executable, a desktop entry (by name or by content), or anything else is refused, since any program can print a link. Web links go through kuma-platform's opener, which allows only http and https.

## Kamuy (`kuma-monitor`)

- **Beat**: Kamuy's update, once a second. A background task reads the processes and asks niri for its windows, then sends the results to the window. The interface never reads them itself, so a slow disk cannot freeze it.
- **App group**: one row in the table, for an app and its helper processes. A process belongs to the app whose window it has, or else to its nearest parent with a window. If there is neither, it is grouped by its own name.
- **Background summary**: one row for background services that do not belong to an app.
- **Drive health** (`drives.rs`): what udisks2 says about each drive, read once a minute, or every five seconds during a self-test. Apart from closing processes, starting a self-test is the only thing Kamuy does to the computer.
- **Private pages**: the memory Kamuy shows, which is the memory in use minus the part shared with other programs.

## Principles

Four rules guide kumaUI's design. If the code stops following one, fix the code or change the rule here.

- **Ask, don't assume.** Find out how things are when it matters, instead of relying on an old answer. For example, check which compositor socket exists, and check whether a window is still open. If there is no answer, show nothing instead of something out of date (ADR-0003, ADR-0012).
- **Hold nothing.** Free memory when its reason for being there ends. When an item leaves a list, its images go too. Measure before keeping an optimization. Switching to mimalloc did not help, so it was removed (ADR-0011).
- **Yield.** Do not get in the system's way. The shell never blocks sleep or the end of a session, and the only lock it holds is the lock screen's. It only follows what the compositor does, unless the user asks for a change. Background checks stay quiet when all is well.
- **Own your wires.** Private keys never enter the shell. Nostr keys stay with the Nostr daemon, which decides how they are used. Anything running as the same user is trusted. Keep protocol code small enough to read, and let the user control the shell with `kuma-shell msg` (ADR-0003).

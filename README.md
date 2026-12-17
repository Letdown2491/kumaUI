# kumaUI

kumaUI is a Wayland desktop: a shell, a file manager, a terminal, and a system monitor. It is written in Rust with [gpui](https://github.com/zed-industries/gpui), the UI framework from the Zed editor.

It is made for [kumaOS](https://github.com/Letdown2491/kumaOS), a Fedora-based atomic system that runs the [niri](https://github.com/YaLTeR/niri) compositor. The shell also works on sway, and the apps do not need kumaOS.

| App | Command | What it is |
|---|---|---|
| kuma-shell | `kuma-shell` | The bar, dock, launcher, panels, notifications, and lock screen |
| Koguma | `kuma-files` | The file manager |
| Higuma | `kuma-term` | The terminal |
| Kamuy | `kuma-monitor` | The system monitor |

There is also `kuma-greeter`, the login screen, which is built with the shell.

The shell takes its colors from your wallpaper, and the apps follow it. Without the shell, or with its wallpaper colors turned off, the apps use their built-in colors. You can also choose your own accent color in Koguma.

![The kuma-shell bar (workspaces, clock, widgets) and the dock, in colors taken from the wallpaper](docs/kumaUI.webp)

## The shell

### Bar

Add, remove, and drag widgets on the Widgets page in Settings. Where a widget has more than one look, you choose between its icon, its text, or both.

The built-in widgets are:

- **Windows and apps:** apps, workspaces, window title, system tray
- **System:** System, CPU, memory, CPU temperature, disk, battery, power profile
- **Sound and display:** volume, microphone, brightness, media
- **Network:** internet, VPN, Bluetooth
- **Everything else:** Status, clock, keyboard layout, notifications, weather, Nostr Signer, Kuma Updates

On niri, right-click a workspace to name it, rename it, or remove its name, and to give it an icon. The shell keeps names in `~/.config/niri/local.kdl`, so they last after you log out. niri keeps a named workspace even when it is empty, and puts named workspaces first when you log in. The icon is kept with the name in the shell's settings, and the workspaces widget can show icons and names, only icons, or only names. When it shows both, a workspace can also be set to show only its icon.

Two of them combine others. **System** covers the CPU, memory, temperature, and disk. It is a single icon until something needs attention, and then says what. **Status** covers the network, volume, and battery, and opens quick settings.

Some widgets only show when there is something to show, such as VPN, Keyboard layout, Media, and the system tray. The tray opens an app's own menu.

You can also [write your own widget](docs/widgets.md) with a small script.

### Dock

The dock holds pinned apps and open windows. It is off until you turn it on in Settings.

- **Click** an app to go to the window you used last. Click again for its next window.
- **Middle-click** to open a new window, or **scroll** to switch between its windows.
- **Right-click** for its windows, its own shortcuts, and pinning. **Open on workspace** in the same menu, or in the app's right-click menu in the launcher, makes the app open on the workspace you choose. Its windows go there however the app is opened, and opening it from the dock or launcher takes you along. Name the workspace to keep the choice, as numbers change when workspaces come and go.
- **Drag** an app into a gap between the pins to pin or move it. Drag a pin off the dock to unpin it.

Settings also has its position, size, auto-hide, screens, and the order of its pins. If there are too many apps for the screen edge, the icons get smaller, and then the dock scrolls.

### Panels

- **Launcher:** search for an app or a setting as you type, or type a calculation. The apps you use most come first. Choosing a setting opens the place to change it. A switch on the Bar page of Settings leaves settings out.
- **App switcher:** hold Alt and press Tab to step through your open apps, most recently used first, from every workspace and screen. Shift+Tab goes back, Alt+` steps through the selected app's windows, Q closes the selected window, and Escape cancels. Let go of Alt to switch. On niri, the shell adds these keys to `~/.config/niri/local.kdl` and turns off niri's own switcher.
- **Quick settings:** sound, brightness, Wi-Fi, Bluetooth, night light, Do Not Disturb, Keep awake, the power profile, and the power options. Use the arrows to choose a speaker, join a network, set the night light's schedule, or choose how long to keep the screen awake.
- **Settings:** choices for the whole shell, such as the bar, dock, displays, idle times, and wallpapers. Other options are where you use them: weather is in the weather panel, for example.
- **Others:** notifications, the calendar, media, weather, and the rest open from their widgets.

Every panel also works from the keyboard. Tab moves through the controls in order, the arrow keys move to the nearest one on screen, Enter or Space chooses, and Left and Right move a slider. When a list of choices opens, such as on the Displays page, Tab and the arrow keys stay in it until you choose or press Escape. The launcher has keys of its own. In any text field, Ctrl+A selects all of its text.

A short message appears under the bar when the volume, microphone, brightness, power profile, or Do Not Disturb changes, whatever changed it. One also appears when a shortcut turns Keep awake on or off.

### Lock screen and passwords

The lock screen covers every display. The compositor holds the lock, so the screen stays locked even if the shell crashes. When the shell starts again, the lock screen comes back.

You can unlock with your password, or with a fingerprint if your reader is set up with fprintd. You can type a password at any time, without waiting for the reader. Password prompts and the login screen also work with both.

[ADR-0008](docs/adr/0008-pam-chain-skips-uninstalled-services.md), [ADR-0019](docs/adr/0019-fingerprint-auth-two-stacks.md), and [ADR-0020](docs/adr/0020-compositor-held-session-lock.md) explain how this works, and which PAM services it uses.

### Kuma Updates

On kumaOS, this widget shows when a new kumaOS release or Fedora updates are available, and highlights security updates. Its panel shows the two separately, each with its own button, and asks for your password before installing. Installing Fedora updates builds a new system on your computer, so on a computer that uses the published kumaOS image, the panel warns you first. It also lists settings that only an update can add, such as the language you chose when installing, with an Update button for them. It offers a restart only when something is ready. A third section lists firmware updates from fwupd, such as a new BIOS or SSD firmware, and installs them one device at a time after warning that firmware can't be rolled back. The widget does not exist on other systems.

### Keyboard shortcuts

`kuma-shell msg` controls the running shell, so you can use it in your compositor's keyboard shortcuts:

| Command | What it does |
|---|---|
| `launcher` | Open or close the launcher |
| `switcher [next\|previous\|windows]` | Step the app switcher to the next app, the one before, or the selected app's next window, opening it if needed |
| `quick-settings` | Open or close quick settings |
| `keep-awake` | Turn Keep awake on for 1 hour, or off |
| `settings [page]` | Open Settings, on a page if you name one: `bar`, `widgets`, `dock`, `displays`, `idle`, `wallpapers`, or `about` |
| `notifications` | Open or close the notifications panel |
| `do-not-disturb` | Turn Do Not Disturb on or off |
| `updates`, `nostr` | Open or close that panel |
| `volume-up`, `volume-down`, `volume-mute` | Change the volume |
| `mic-mute` | Mute or unmute the microphone |
| `brightness-up [step]`, `brightness-down [step]` | Change the brightness, by 5% unless you give a step |
| `media play-pause`, `media stop`, `media next`, `media previous` | Control the media player |
| `workspace <number>` | Go to a workspace, counting from 1 |
| `layout <next\|previous\|number>` | Change the keyboard layout, counting from 1 |
| `notify <title> <message>` | Show a notification. Quote a title with spaces. With only a message, there is no title |

For example, `kuma-shell msg volume-up`. The volume, microphone, brightness, media, workspace, and layout commands work even when the shell is not running. These commands keep working through every 1.x release, and [docs/compatibility.md](docs/compatibility.md) lists the older names that still work.

## Koguma, the file manager

![Koguma with its sidebar, a folder in the grid view, and the details pane](docs/kuma-files.webp)

- **Browse** with tabs, in a list or a grid. The sidebar has your folders and bookmarks, recent files, the trash, network shares, and removable drives.
- **Preview** text, images, PDFs, EPUB books, and videos in the details pane. Press Space for Quick Look.
- **Copy, move, rename, compress, and extract.** You can cancel most long operations while they run. Cancelling a copy or move keeps the files already done, and Ctrl+Z undoes it. Undoing a copy moves the copy to the trash, and undoing a replace puts the replaced file back. The history button in the status bar lists this session's operations, with Undo for the newest one that can be undone.
- **Search** by typing. It filters the folder right away, then looks in the folders inside it. You can also search inside files. The funnel button filters by type, size, and date modified.
- **Checksums** in the details pane: compute a file's SHA-256 or another type, then paste the value a download page lists to compare.
- **Format a USB drive or memory card** as exFAT, FAT32, NTFS, or ext4, with a password if you like. Its menu in the sidebar has Format…. A drive Fedora can't read, such as a blank card, shows in the sidebar too.
- **Connect to a server** over SFTP, FTP, or SMB. Network bookmarks stay in the sidebar, so you can reconnect later.
- **Go back in time** on systems with kumaOS snapshots. Browse an older version of a folder and restore files from it.

Press F1 for all the keyboard shortcuts.

Koguma is also an image, PDF, and video viewer. These files open in their own window from Koguma, and from other apps if Koguma is your default app for them. In the viewer:

- **Images and SVGs:** zoom, pan, and rotate.
- **PDFs:** move between pages with Page Up and Page Down.
- **Videos:** press Space to play or pause, J and L to jump 10 seconds, + and - for the volume, M to mute, and F11 for full screen.
- **Any of them:** the arrow keys open the next or previous file of the same kind in the folder.

Sound files and Ogg videos open in your default app for them.

Some features use tools already on your system: `pdftocairo` for PDFs, `gio` and gvfs for network shares, and `tar`, `unzip`, or File Roller for archives. If a tool is missing, its feature is not available, but everything else works.

### Video and sound formats

Koguma uses the FFmpeg libraries for video, sound, and AVIF images. It opens only these formats, whatever the file's extension says:

- **Files:** MP4, M4V, MOV, M4A, AVIF, Matroska, WebM, AVI, MP3, WAV, FLAC, and Ogg
- **Video:** H.264, HEVC, VP8, VP9, AV1, MPEG-4 Part 2, and MJPEG
- **Sound:** AAC, Opus, Vorbis, MP3, FLAC, ALAC, AC-3, E-AC-3, DTS, and common PCM formats

Files in other formats show an icon or no preview. If a video's sound is in another format, the video plays without it.

Your system's FFmpeg also has to support the format. If it does not, Koguma says so. For example, Fedora's own FFmpeg does not support HEVC, but the one from RPM Fusion does.

## Higuma, the terminal

![Higuma, translucent over the wallpaper](docs/kuma-term.webp)

Higuma works with any shell. It has tabs, smooth scrolling, clickable links, and it reflows text when you resize the window.

| Keys | What they do |
|---|---|
| Ctrl+Shift+T, Ctrl+Shift+W | Open or close a tab |
| Ctrl+Shift+N | Open a new window in the same folder |
| Ctrl+Tab, Ctrl+Shift+Tab | Go to the next or previous tab |
| Ctrl+Shift+1 to 9 | Go to that tab |
| Ctrl+Shift+C, Ctrl+Shift+V | Copy or paste |
| Ctrl+Shift+F | Search. Ctrl+Enter switches to a regular expression |
| Ctrl+Shift+Z, Ctrl+Shift+X | Go to the previous or next prompt |
| Ctrl+=, Ctrl+-, Ctrl+0 | Make the text bigger, smaller, or the normal size |
| Ctrl+click | Open a link, or a file or folder that a program shows as a link |

You can also select text and middle-click to paste it, or right-click to copy and paste. Right-click a link to open it or copy it. For a file or folder, Copy path copies its path. Drop files or folders onto the window to type their paths, quoted so the shell reads each as one word.

With [shell integration](docs/handoffs/kumaos-term-shell-integration.md), Higuma can also jump between prompts and show a program's status on its tab. It supports the kitty keyboard protocol and notifications from programs. If a program tries to change your clipboard, Higuma shows you the text and asks first. Closing a tab or the window while a program such as an editor or ssh is still running asks first too. When a program rings the bell in a tab you can't see, the tab gets a dot until you open it, and an unfocused window is marked urgent in niri.

`kuma-term -e <command>` runs a command instead of your shell, and closes when it ends. Programs can check for `KUMA_TERM=1` to see that they are running in Higuma.

Its settings are in `~/.config/kuma-term/kuma-term.conf`. The color names match kitty's, so you can paste in the colors from a kitty theme. While the shell shares its wallpaper colors, they replace the background, text, and cursor colors, but not the 16 terminal colors. Other settings include `font_family`, `font_size`, `scrollback_lines`, `background_opacity`, and `copy_on_select`. [docs/file-formats.md](docs/file-formats.md#kuma-termconf) lists them all.

## Kamuy, the system monitor

![Kamuy with its CPU, memory, disk and network tiles above the table of apps](docs/kuma-monitor.webp)

Kamuy shows your CPU, graphics, memory, temperature, disks, and network, with a table of what is using them. Click a card for more detail, such as the graphics card's memory and power. Only AMD graphics cards are supported so far. The drives card says whether your drives are healthy, and opens onto their wear, temperature, and a button to run a self-test. On a laptop it also shows the battery: its charge, what it is doing, the power going in or out, and the time left. Click the battery card for its health, charge cycles, and charge limit.

The table lists **apps** instead of separate processes. A browser and all its helpers share one row, and you can click it to see them all. Background services are grouped together too. Memory counts only what belongs to that app, not what it shares with others.

- **Type** to filter the table.
- **Click** a column to sort by it, and click it again to reverse the order. Kamuy remembers your sorting and filter, which cards are open, and which apps are unfolded.
- **Double-click** a row, or choose it with the arrow keys and press **Enter**, for its details: the full command, its folder, what started it, and how long it has run. Press Escape to close them.
- **Use the arrow keys** to choose a row, then press **Ctrl+K** to ask that process to close. If it does not, press Ctrl+K again, then Enter, to force it to quit.

Kamuy is named after the Ainu spirit that lives in the bear.

## Build and install

First, download gpui and add kumaUI's changes to it. You only need to do this again when the changes or gpui's version do ([VENDORED.md](VENDORED.md) has the details):

```
./scripts/vendor-gpui.sh
```

### With Podman

```
./scripts/build.sh build --release
```

You need Podman, Git, curl, and tar. The first build takes longer, as it sets up a Fedora 45 container with Rust and everything else it needs. Later builds only rebuild what has changed.

This **installs the apps for your user**. The programs go in `~/.local/bin`, with menu entries and icons for Koguma, Higuma, and Kamuy. Koguma also becomes your default app for folders. To build without installing, put `KUMA_INSTALL=0` before the command.

The container uses Fedora 45 because the apps have to match your system's libraries, including FFmpeg. If your system uses other versions, build without Podman instead.

### Without Podman

Install Rust with [rustup](https://rustup.rs), which picks the version in `rust-toolchain.toml`. You also need a C compiler, clang, and some development packages. On Fedora:

```
sudo dnf install gcc clang-devel pkgconf-pkg-config \
  fontconfig-devel freetype-devel libxkbcommon-devel pam-devel \
  libavcodec-free-devel libavformat-free-devel libavutil-free-devel \
  libswscale-free-devel libswresample-free-devel
cargo build --release
```

If you use RPM Fusion's FFmpeg, install its `ffmpeg-devel` in place of the five `-free-devel` packages. The PDF tests also need `poppler-utils`. The programs are in `target/release`, and nothing is installed.

When your system moves to a new major version of FFmpeg, Koguma has to be rebuilt. Run `cargo clean --release -p ffmpeg-sys-next` first, so the build does not use the old version's details.

To build Koguma without FFmpeg, video, or AVIF support:

```
cargo build --release -p kuma-files --no-default-features
```

### What you need to run it

- **The shell:** a Wayland compositor that supports `wlr-layer-shell`, and PAM. It should also support `ext-session-lock`. Without it, the lock screen is an ordinary window on top of the others, which is less secure. The shell is made for niri and also works on sway. Hyprland has not been tested.
- **The apps:** a Wayland compositor. They do not need layer-shell.
- **Fingerprints:** optional, with fprintd and an enrolled finger.

## Project docs

- [CHANGELOG.md](CHANGELOG.md): what changed in each release
- [docs/widgets.md](docs/widgets.md): how to write a bar widget
- [docs/compatibility.md](docs/compatibility.md): what keeps working through every 1.x release
- [docs/file-formats.md](docs/file-formats.md): the settings and saved-state files, and what keeps working between versions
- [CONTEXT.md](CONTEXT.md): how the code is organized, and what its terms mean
- [docs/adr/](docs/adr/): the main technical decisions, and the reasons for them
- [VENDORED.md](VENDORED.md): why gpui is included, and what kumaUI changes in it
- [AGENTS.md](AGENTS.md): how to build, test, and release kumaUI, with the rules for AI agents
- For kumaOS: the [login screen](docs/greeter-deploy.md), [session startup](docs/session-deploy.md), and [widgets](docs/widgets-deploy.md)

`docs/research/`, `docs/handoffs/`, and the plans in `docs/` record work at the time it was done. They are not kept up to date.

## Status

kumaUI is a personal project, developed and tested mainly on one laptop running kumaOS 45 with niri. kumaOS includes the apps. There are no packages for other systems, so build them as described above.

## License

[MIT](LICENSE)

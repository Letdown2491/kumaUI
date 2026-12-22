# Changelog

What changed in each release of kumaUI. Each release lists the version of every app in it. If an app's version is the same as in the release before, it had no changes of its own.

To add an entry, put it under Unreleased in the same commit as the change. Say what changed for the reader, and anything they need to do. The reason for the change belongs in the commit message. Use Added, Changed, Fixed, or Removed, as `scripts/release.sh` uses those headings to choose the next version number. Keep each entry on one line, because GitHub keeps line breaks in release notes.

## Unreleased

## v1.0.0 (2026-12-21)

kuma-shell 1.0.0
kuma-files 1.0.0
kuma-term 1.0.0
kuma-monitor 1.0.0

kumaUI 1.0: stable, audited, and promising not to break your setup before 2.0.

### Added

- [docs/compatibility.md](docs/compatibility.md) lists what keeps working through every 1.x release: your settings and saved files, bar widgets, the `kuma-shell msg` commands, and the apps' arguments and names.
- `kuma-shell msg launcher` and `kuma-shell msg do-not-disturb` are the new names for `launcher-toggle` and `notifications-dnd`, and `previous` now works for `switcher`, `layout` and `media`. The old names keep working until 2.0, so key bindings need no change.

### Changed

- `kuma-shell msg layout <number>` counts keyboard layouts from 1, like workspaces, so `layout 1` is the first layout. It used to count from 0: if a key binding of yours uses `layout 0`, add 1 to its number.
- `kuma-shell msg notify` takes its first argument as the title, so a quoted title can have spaces. A single argument is a message with no title. It used to take the first word as the title.
- `kuma-shell msg nostr` with no link opens or closes the Nostr Signer panel, as the README says. It used to only open it.
- Koguma's format dialog erases a drive only when you click its button. Enter in the name field no longer starts it, and clicking a locked encrypted drive in the sidebar says Koguma can't unlock it instead of offering to format it.
- Higuma's font size can be 6 to 72 points, in its settings and with the zoom keys. A size outside that range is ignored.
- Higuma only starts new tabs in a folder a shell reported if the report names this computer, so a remote shell over ssh can't choose where a local tab opens.
- The Wi-Fi panel asks for a password in the network's own row, with a button to show the password and Cancel and Join buttons. It used to open under the list and grew past the edge of the panel as you typed.

### Fixed
- Joining a Wi-Fi network that needs a password works again. Since 0.10.0, every secured network the computer had not joined before failed with "nmcli connect failed". The password now goes straight to NetworkManager, a failed join says why (such as a wrong password), and it no longer leaves a saved network behind.
- kumaUI no longer reads the same app folders twice on kumaOS, where `XDG_DATA_DIRS` already names the Flatpak folders, and ignores a relative `XDG_DATA_HOME` or `XDG_RUNTIME_DIR` as the spec asks.
- Koguma and Kamuy run without the single-instance socket when there is no `XDG_RUNTIME_DIR`, instead of making one in `/tmp` that another account could take first.
- The shell and the apps find the running niri (or sway) by the socket that answers, not a crashed session's leftover.
- A disk on a FUSE file system that reports huge sizes no longer shows a wrong use, and a CPU temperature below zero is read the same way everywhere.
- Kamuy: the SIGKILL after a SIGTERM reaches only the process that was asked to close, even if its number has been reused since, and clicking another row drops the armed card. The card now says the process "has not closed yet".
- Kamuy: a change made just before closing the window is saved.
- Kamuy: unplugging a network or disk device no longer shows zero traffic for a second, and a failed read can no longer show a huge spike.
- Kamuy: the details show the user's name for accounts that aren't in `/etc/passwd`, such as systemd-homed and network accounts, and a process that changes to another user (sudo, passwd) leaves the table.
- Higuma: the clipboard question from a program ignores keys for its first half second and takes only a plain `y`, so a `y` typed for the program can't approve it. It names the tab that asked.
- Higuma: the hint over a link shows where the link really goes, and Copy path copies a link with control characters in its path as the link, so it can't run anything when pasted.
- Higuma: pasting with the middle button or the menu waits while a question is up, as dropping files does.
- Higuma: a config file that includes itself is read once, `color+5` no longer sets color 5, and a color a program set is the one it reads back.
- Higuma: a folder named with a stray `%`, such as `100%`, is reported and its links open, and an escape sequence cut short with CAN or SUB can no longer turn later output into a notification.
- Koguma: a second Shift+Delete, or a second Delete in the trash, now acts only on what the first press armed. If the selection moved in between, it arms again instead. Shift+Delete also waits while a copy is running.
- Koguma: pasting onto a link to a missing file no longer writes through the link, and a rename can no longer replace a file made at that name a moment before.
- Koguma: a rename with `/` in the name is refused instead of moving the file, and changing only a name's case works on FAT and exFAT drives.
- Koguma: if moving several files to the trash fails partway, Ctrl+Z still brings back the ones that went.
- Koguma: dropping files from other apps says it isn't supported yet, instead of promising it.
- Koguma: Connect to Server keeps the colon in an SSH key fingerprint, opens the right folder when another app mounts something at the same time, and accepts a user name with `@`, such as a Microsoft account.
- Koguma: drives over 2 TiB are formatted with a GPT table, so the whole drive can be used.
- Saving a settings or state file that is a link (from a dotfiles manager) now writes to the file it points at, keeping the link and the file's permissions.
- Koguma: Open With hands over file names that aren't UTF-8 exactly, and follows the desktop entry rules for `%%`, codes inside an argument, and the old `%d` and `%n` codes.
- `kuma-shell msg` exits with an error when the running shell refuses the request, so scripts can tell.
- `kuma-shell msg workspace` takes 1 to 255 and shows the usage otherwise, and a huge brightness step no longer turns the screen off.
- The lock screen and the greeter no longer send the password to a second secret question, such as a one-time code. They answer it with nothing, as the admin prompt does, so it fails honestly.
- Editing a password field no longer leaves copies of it in freed memory.
- A program sending its request to the shell a byte at a time can no longer hold up keybinds.
- The weather fetch uses https only, also when it is redirected.
- A nostrconnect link no longer keeps the signer's vault open while nobody is there.

- Lock before suspend now makes the computer wait until the lock screen is up before it sleeps, at most 3 seconds, so waking it never shows the desktop for a moment.
- Higuma: a tab closes when its shell exits, even when a program started from it in the background still has the terminal open, and `kuma-term -e` closes when its program ends.
- Higuma: closing a tab hangs up its terminal, so programs still reading from it stop, and the tab's memory is freed.
- Higuma asks before closing while a program started with `-e` runs, and while a pipeline whose first program already ended is still going.
- Higuma: `kuma-term -e` with a program that isn't there says so and exits with 1, instead of crashing.
- Higuma: a keyboard mode a program left behind no longer makes Ctrl+C, Ctrl+D and Ctrl+Z stop working. `reset` clears it, and a full-screen program's mode ends when it leaves the alternate screen.
- Higuma: a program can no longer make Higuma buffer an endless escape sequence. Anything past 1 MiB is dropped.
- Higuma: pasting text with a hidden end-of-paste marker inside another can no longer run the rest of the paste as typed commands.
- Higuma: dropping a file whose name has a backslash and a quote can no longer run commands in fish.
- Higuma: titles and folders a program reports are cleaned of control characters and cut to length everywhere they show, not only in the window title.
- Higuma: a program printing notifications in a loop no longer freezes every tab. Notifications are sent from one queue, and a flood is dropped.
- Higuma: program status reports with an `id` keep their own records, as the protocol says, instead of all landing on one.
- Koguma copies folders with their links kept as links, dangling ones too, and with their permissions: a private folder stays private, and its files are never readable by others while they copy.
- Koguma: a copy or move that fails or is cancelled partway removes its half-copied file or folder, and Ctrl+Z is offered only when there is something to undo.
- Koguma refuses to copy or move a folder into itself, instead of copying until the disk is full.
- Koguma: undoing a copy moves the copy to the trash instead of deleting it, so later edits to it can be got back.
- Koguma: undoing a replacing move puts the replaced file back, as undoing a replacing copy already did. The replaced files waiting for an undo are cleared when the undo is no longer possible and when Koguma quits, instead of being left beside the new ones.
- Koguma: undoing a trash works when something with the same name was trashed before.
- Koguma: compressing files found by a search archives those files, not same-named ones in the current folder.
- Koguma: copying a folder with a FIFO in it fails with a message instead of hanging.
- Koguma: opening a file no longer rewrites the shared list of recent files. Other apps' entries, file types, groups and private flags are kept as they were, names with `&` or `'` are no longer damaged, and the list isn't cut to 1,000 entries. Forget removes only that file.
- Koguma: a FIFO or device file no longer hangs the preview, thumbnails, content search or the book and video readers.
- An app's desktop file in `~/.local/share/applications` now replaces the system's copy everywhere: one with `Hidden=true` or `NoDisplay=true` hides that app from the launcher, the dock and Open With, and one with another `Exec` is the one that runs. A later `NoDisplay=false` no longer undoes `Hidden=true`.
- Koguma and Kamuy: two launches at the same moment open one window, not two instances, and a hiccup in accepting a launch no longer lets the next one start a second instance. Koguma hands over folder names exactly, also ones that aren't UTF-8 or that start or end with a space.
- Koguma: a move to another drive that can't delete every original no longer deletes the finished copy too. The files are then in both places, never in neither.
- Koguma: extracting an archive next to a folder of the same name makes a new folder, such as "Photos (2)", instead of writing over the files in that folder.
- Koguma: an SVG can no longer make Koguma read other files, such as one that would read until memory runs out.
- Koguma: `kuma-files .` and other relative folders open the folder you ran it from, also when Koguma is already open.
- Koguma: adding or removing a bookmark keeps other apps' network bookmarks in the shared bookmarks file.
- Koguma and Kamuy: a saved state file with a byte that isn't UTF-8 is still read, instead of being treated as missing and saved over.
- Kamuy: pressing Ctrl+K again after a process ended can no longer end the process that moved into its row. The keys act only on the process you chose.
- Kamuy: one failed request to niri no longer folds every app into the background list for a moment.
- Photos over about 22 megapixels and 8K wallpapers decode again. The limit on decoded size was too low for them.
- The shell: a second password request while one is open no longer makes the first one fail with "Wrong password".
- The shell runs `pkexec`, `kuma` and `fwupdmgr` by their full paths when installing updates, so a program of the same name earlier in your PATH can't get root.
- The shell shows no notification toasts or app switcher on a locked screen, even when the compositor refused the session lock.
- The shell keeps at most 16 KiB of a notification's text, so an app can't fill its memory with huge notifications.
- Tray icons from apps that register by object path, such as those using libayatana-appindicator, now show.
- A bar widget whose script leaves a background process holding its output no longer leaves a zombie process behind on every run.

## v0.19.0 (2026-12-15)

kuma-shell 0.19.0
kuma-files 0.14.0
kuma-term 0.12.0
kuma-monitor 0.10.0

### Added

- Kuma Updates lists settings that only an update can add, such as the language or typing support you chose when installing kumaOS, with an Update button for them. It used to say everything was current, so only `kuma doctor` told you. This needs kumaOS 45.16.0 or later.
- Koguma can format a USB drive or memory card as exFAT, FAT32, NTFS, or ext4, with a name and an optional password. Use Format… in the drive's menu in the sidebar. Drives that aren't mounted now show there too, dimmed: a click opens one, and a blank card or one Fedora can't read offers a format.
- An app can open on a workspace of your choice. Choose it from Open on workspace in the app's menu in the dock or the launcher. Its windows go there however it is opened, and opening it from the dock or launcher takes you along. A named workspace is kept by its name, so name the ones you use for this.
- On niri, right-click a workspace on the bar to name it, rename it, or remove its name, and to give it an icon from a short list. Names are kept in niri's `local.kdl`, so they last after you log out, and the icon goes with the name. The workspaces widget can now show icons and names, only icons, or only names: choose on the Widgets page. With icons and names, a workspace can also show only its icon. The dock's and launcher's workspace lists show the icons too. Going back to an older version means taking the `workspace` blocks out of that file by hand, or display settings stop being saved.
- You can type Chinese, Japanese, Korean and other languages through Fcitx 5 in the launcher, the weather panel's place search, Koguma, Higuma and Kamuy's filter. What you are putting together shows underlined where you type, and the input method's choices open beside it. Password fields leave the input method off.

### Changed

- The Nostr Signer panel is redesigned. Three tabs replace the five icons: Requests (with what happened before underneath), Apps (where you pair one), and Your key. The header shows whose key it is, as its start and end, and one button that says whether it is unlocked and locks or unlocks it. Requests say what the app wants in words, such as "wants to post a note", and an app's trust level reads as what it may do without asking. Revoke and Delete are now Block and Forget. When the key is locked, or there is none yet, that is all the panel shows.

### Fixed

- The shell no longer stalls while the Nostr Signer panel is open. The panel checked with the signer every few seconds on the shell's main thread, so a slow signer could freeze the bar and every panel.
- Panels that open under a bar widget, such as CPU or a tray menu, stay under the bar when it doesn't fill the screen. Near either end of a short bar they used to hang past it.

## v0.18.0 (2026-12-13)

kuma-shell 0.18.0
kuma-files 0.13.0
kuma-term 0.11.0
kuma-monitor 0.9.0

### Added

- Your settings and saved state come with a promise. [docs/file-formats.md](docs/file-formats.md) lists every file kumaUI keeps, what you can rely on when you update or go back, and what happens to a value an app doesn't know. Koguma and Kamuy now keep what a newer version saved, as the shell does with its settings, and the shell keeps bar widgets that only a newer version has. Going back works this way to this release or a later one.

### Fixed

- Emoji show in notifications and everywhere else in the shell again. On computers with both of kumaOS's emoji fonts, the shell could pick the one it can't draw and leave a blank space.
- A Higuma tab with a long title shows its dot when the bell rings or a program reports its status. The title used to push the dot out of sight.
- Koguma's Trash copes with entries written by other apps: lines it doesn't know no longer stop it from reading the Trash, and a `=` in a file's path no longer cuts the path short. Files in a folder you can open but not list can now go to the Trash.
- Koguma reopens with the same tab in front. It could pick the wrong one when a tab before it was the Trash, Recent or a snapshot, which are not reopened.
- Higuma's `font_fallbacks` works with a space after each comma when the font names are in quotes. It used to skip every font after the first.
- The Wi-Fi panel lists a network with several access points once. It could show it more than once, with only one of them marked as connected.
- A setting you change and then change back stays as you chose it. After going back to an older version, the shell, Koguma and Kamuy could save a newer version's value over it.
- A custom widget stays on the bar when its `widget.toml` can't be read for a moment, such as while you save a change or fix a typo. Only deleting its folder takes it off.
- The shell gives back memory sooner after you look through wallpapers. It could hold on to about 50 MB it no longer needed.

## v0.17.0 (2026-12-12)

kuma-shell 0.17.0
kuma-files 0.12.1
kuma-term 0.10.1
kuma-monitor 0.8.0

### Added

- **Kamuy:** a graphics card tile, with how busy the card is, its temperature, and its memory. Click it for more. Only AMD cards are supported so far, and others say so.
- **Kamuy:** a drives tile that says whether your drives are healthy. Click it for their temperature, wear, and hours of use, and to run a self-test, which asks for your password. Drives that don't report their health say so.
- **Kamuy:** double-click an app or process, or press Enter on it, to see its full command, folder, parent, user, state, threads, and how long it has run.
- **Kamuy:** click a column again to reverse its order.
- **Kamuy:** it now remembers which cards and apps you had open, as well as your sorting and filter.
- The launcher finds settings as well as apps. Type "night light" or "dock size", and Enter opens the place to change it. To search only apps, turn off "Find settings in the launcher" on the Bar page of Settings.

### Fixed

- The lock screen no longer leaves a file open after every fingerprint check. After many hours locked, the shell could run out of open files, and unlocking might then have failed. Restart the shell after updating to clear the ones already open.
- Unlocking with a password now ends the fingerprint check at once, instead of leaving the reader busy for up to 30 seconds.
- Apps opened from the shell no longer inherit files it has open.
- An update or firmware install that hangs no longer says Installing forever. After an hour (45 minutes for firmware), the Updates panel says it's taking much longer than expected, and offers to check again. The install is never stopped, as that could do more harm.
- A firmware service that stops answering no longer leaves the Updates panel checking forever.

## v0.16.1 (2026-12-09)

kuma-shell 0.16.1
kuma-files 0.12.1
kuma-term 0.10.1
kuma-monitor 0.7.0

### Fixed

- Kuma Updates no longer says your packages are up to date when kuma couldn't check them, for example with no network. It shows the check as failed with kuma's reason, and keeps the last list it had.
- Koguma no longer hangs when you compute the checksum of a named pipe, and no longer reads forever from a device such as `/dev/zero`. Only regular files have a checksum, and anything else says so at once.
- Koguma's date filters put a file on the day it was modified even across a daylight-saving change. They used today's offset from UTC for every file, so a file saved late on the night before the clocks changed could count as the wrong day.
- After an undo, Koguma's status line says the operation was undone, instead of suggesting Ctrl+Z, which would undo the one before it.
- Higuma leaves control characters out of its window title and caps its length, as it already did for tab labels, so a program's title can't put line breaks or escape codes in the dock or the app switcher.

## v0.16.0 (2026-12-09)

kuma-shell 0.16.0
kuma-files 0.12.0
kuma-term 0.10.0
kuma-monitor 0.7.0

### Added

- Koguma shows which files are cut and which are hidden. A cut file gets a dashed outline until you paste it, and hidden files, shown with Ctrl+H, are drawn at half strength. Both work in list and icon view.
- Koguma's Trash icon in the sidebar shows when the trash has something in it, including files trashed from other apps or on a removable drive. Empty Trash is greyed out while the trash is empty.
- Koguma's details pane can show a file's checksum. Click Compute SHA-256, then paste the value a download page lists to compare: Koguma reads its type (MD5, SHA-1, SHA-256 or SHA-512) from its length, hashes the file again if needed, and says whether they match. Big files hash in the background with progress, and moving to another file cancels. Copy puts the value on the clipboard.
- Koguma lists this session's recent file operations. Click the history button at the right end of the status bar to see what was copied, moved, renamed, trashed or deleted, when, and how much. The newest operation that can be undone has an Undo button, and a running one shows its progress with Cancel.
- Koguma can filter a folder by type, size, and date modified. The funnel button in the toolbar shows a row of filters: pick several types at once (each shows how many the folder holds), a size, or a date preset or range from a calendar. They combine with typing to filter and with searches, show how many items are left, and reset when you open another folder.
- Kuma Updates lists firmware updates from fwupd, such as a new BIOS, Secure Boot list or SSD firmware, and counts them in the widget. Each device has its own Install, which first warns that firmware can't be rolled back, and installs run one at a time with their progress. A restart is offered only when a device needs one, and a failed check says so and keeps the last list.
- The shell has its own app switcher, in place of niri's. Hold Alt and press Tab to step through your apps, most recently used first, from every workspace and screen, with Shift+Tab to go back. An app with more than one window shows how many on its icon, and Alt+` steps through the selected app's windows. Q closes the selected window, Escape cancels, and letting go of Alt switches. The keys are added to niri's `local.kdl` when the shell starts, so they need no setup.

### Changed

- Higuma's window is named after its active tab: the title your shell sets, such as the running program, or else the folder it is in. The dock's window menu, niri, and the app switcher can now tell terminals apart, where every window used to be called Higuma.
- In Koguma, Ctrl+Z undoes a whole operation, such as every file of a paste, instead of one file at a time. Pressing it again goes further back, rather than redoing what was just undone.
- Koguma's code is split into smaller parts. Its file browser was one file of over 18,000 lines, and each area, such as file operations, Quick Look, and the sidebar, now has a file of its own. Nothing changes in how Koguma works.

### Fixed

- Koguma's details pane on the right now sits beside the files, under the tab bar and toolbar. It used to run the full height of the window and squeeze them, cutting off the path.
- Kuma Updates now shows a new kumaOS release on a computer that builds its own system. kuma can't compare the images there, so it called the release unknown and the widget stayed hidden, even though kuma named both versions. The shell now compares the versions.

## v0.15.0 (2026-12-08)

kuma-shell 0.15.0
kuma-files 0.11.0
kuma-term 0.9.0
kuma-monitor 0.7.0

### Added

- Higuma opens links to files and folders that programs mark as links, such as `ls --hyperlink=auto`, ripgrep, and compiler messages. Ctrl+click a folder to open it in Koguma, or a file to open it in its default app. A link to another computer, or to something that could run a program, such as an app's launcher file or an executable, does not open.
- Higuma shows "Ctrl+click to open" when the pointer rests on a link. Right-clicking a link adds Open link and Copy link to the menu. For a file or folder, Copy path copies its path instead of the link.
- Higuma asks before closing a tab or the window while a program is still running in it, such as an editor, ssh, or a build, and names the program. Press Enter or click Close to close, or Escape or Cancel to keep it. A tab at the shell's prompt closes at once, as before.
- Dropping files or folders onto Higuma, from Koguma or another app, types their paths at the cursor, quoted so a space or a quote in a name doesn't split it. Nothing runs until you press Enter.
- Ctrl+Shift+N opens a new Higuma window. It starts in the same folder as the current tab when the shell reports one, and otherwise in your home folder.
- When a program rings the terminal bell in a tab you're not looking at, such as a finished build or a chat mention, Higuma marks the tab with a dot, in the theme's color 4, until you open it. If the window isn't focused, Higuma asks niri to mark it urgent. If a program already shows a status dot on the tab, that dot stays. There's no sound or flash.
- Ctrl+A selects all the text in the shell's text fields, such as the launcher's search, the weather location, and password fields. Typing or pasting then replaces it, and Backspace or Delete clears it. Any other key leaves the text as it was, and a first Escape only drops the selection.

### Changed

- Reset on the Displays page asks before it forgets a display's settings, like other display changes. The display tries its default settings for 15 seconds, and goes back to your saved ones unless you keep them, even if the screen went black. A display that only had a saved position, or that is off, is reset at once.

### Fixed

- With more than one screen, Mod+D opens the launcher, and other panels opened by a shortcut, on the screen you're working on. The shell lost track of which screen had focus after you moved to another one, so they could open on a screen you had left. Each bar now also shows its screen's workspace in the quieter style when another screen has focus.
- Tray apps' menus show their entries. Since tray menus arrived in 0.12.0, every one opened empty and said "No menu".
- The notification bell counts only what still needs you, and goes dark once it has been dealt with. Opening the notifications panel clears ordinary notifications, but a question waiting on an answer stays counted until you answer it. Nostr Signer keeps one notification for its waiting asks, updates it as you answer them, and removes it when none are left. Tapping it opens the signer panel.
- The shell keeps your settings when it reads a settings file from a newer version, for example after going back to an older kumaOS. A choice it doesn't know, such as a new bar width, uses the default for that one setting instead of resetting all of them. Saving changes only what you changed, so settings and choices it doesn't know stay in the file for when you update again. This works from this version on.

## v0.14.0 (2026-12-04)

kuma-shell 0.14.0
kuma-files 0.11.0
kuma-term 0.8.0
kuma-monitor 0.7.0

### Added

- Kamuy has a battery card on laptops. It shows the charge, whether the battery is charging, on battery, or plugged in and held at a charge limit, the power going in or out with a sparkline, and the time left after about half a minute of readings. Click it for each battery's health, charge cycles, charge limit, and make. On a computer without a battery, Kamuy looks the same as before.
- Every panel works from the keyboard now, not just quick settings and Settings. Tab moves through the controls, the arrow keys move to the nearest one on screen, Enter or Space chooses, and Left and Right move a slider. When a list of choices opens, such as on the Displays page, Tab and the arrow keys stay in it until you choose or press Escape.

### Changed

- kumaUI is built on a newer gpui from Zed and needs Rust 1.100.1 to build.

### Fixed

- The Kuma Updates panel works with kumaOS 45.11.0. It shows every step of installing a release, including the download and the build, and it no longer shows a failure on a computer that has no published release to upgrade to.

## v0.13.0 (2026-12-03)

kuma-shell 0.13.0
kuma-files 0.10.0
kuma-term 0.7.0
kuma-monitor 0.6.0

### Added

- Keep awake, in quick settings, stops the screen from locking or turning off when idle. Choose 1 hour, 2 hours, or until you turn it off. Locking the screen also turns it off. While it is on, a cup shows on the quick settings button or the Status widget. To use a keyboard shortcut, set it to run `kuma-shell msg keep-awake`, which turns it on for 1 hour, or off.
- A display change that could leave you unable to see the screen is undone after 15 seconds unless you keep it. This covers the mode, scale, rotation, and variable refresh rate, and turning a display off.
- The Kuma Updates panel can install new kumaOS releases. It shows releases and Fedora updates separately, each with its own button. On a computer that uses the published kumaOS image, it warns you before Fedora updates are built on the computer, since that moves it off the published image. It offers a restart only when something is waiting for one, and when something fails it shows kuma's own message.

### Changed

- The apps are about a third smaller, and the shell uses less memory. Building them takes about twice as long, and crash reports name fewer functions.
- While open, quick settings lists sound devices when they change, not every 2 seconds. It still checks every 30 seconds in case it missed a change.

### Fixed

- The password prompt for admin tasks no longer counts as a wrong password when you use a fingerprint, or when it opens on a computer with fingerprints set up. If the fingerprint doesn't work, type your password and it is checked straight away.
- If you choose two sound devices quickly, the first choice can no longer replace the second.
- Log out works on sway. On niri, a logout that worked no longer logs an error.
- The tray keeps working if part of its code fails unexpectedly. Before, one failure could stop it until the shell restarted.
- With more than one display, each bar's Workspaces widget shows that display's own workspaces. Before, every bar showed the focused display's, so clicking or scrolling on another display's bar switched the focused one and moved the pointer there. A display's current workspace without the focus now shows in a quieter color.

## v0.12.0 (2026-11-30)

kuma-shell 0.12.0
kuma-files 0.9.0
kuma-term 0.6.1
kuma-monitor 0.5.0

### Added

- Scroll over the Workspaces widget to switch workspaces. It stops at the first and last, and a touchpad swipe moves one. A workspace that wants attention has a red dot as well as a red number.
- The dock's menu lists the app's open windows, its own shortcuts (such as New Private Window), New window, and Close window or Close all windows. Windows that match no app have a menu too.
- Right-click an app in the launcher to open it, or to pin it to the dock or unpin it.
- Drag an app into a gap between the dock's pins to pin or move it there, with a line showing where it will land. Drag a pinned app off the dock to unpin it.
- Dock size, on the Dock page in Settings: small, medium (the default, today's size), or large.
- Auto-hide for the dock, on the Dock page in Settings. Windows use its space, and it shows when the pointer reaches its screen edge. It stays while its menu is open or you drag an app.
- The Dock page also sets which screens the dock is on, whether it shows windows from every workspace or only the current one, and whether it has the launcher button. If none of the chosen screens is connected, the dock is on all of them.
- Pinned apps, on the Dock page: drag to reorder them, or remove them, including ones that are not installed.
- Dock settings, in the menu for the dock's launcher button or an empty part of the dock, opens the Dock page.
- `kuma-shell msg settings <page>` opens Settings on a page, for keyboard shortcuts: `bar`, `widgets`, `dock`, `displays`, `idle`, `wallpapers`, or `about`. If Settings is open on another page, it switches to that one, and if it is already there, it closes. `kuma-shell msg settings` works as before.
- In the dock, middle-click opens a new window, scrolling switches between an app's windows, and a red dot marks an app that wants attention.
- A System widget that combines CPU, memory, temperature, and disk. It is one icon until something needs attention, then says what, such as "Memory 93%". CPU, memory, and disk warn after 10 seconds at 90% or more, and clear at 85% or less. The CPU temperature warns a little below the limit its sensor names, or at 90°C when it names none, and clears 5°C lower. Choose Icon and numbers on the Widgets page to always show the CPU and memory numbers. A click opens one panel for all four, with any problem at the top and a button for the system monitor when it is installed. Add it on the Widgets page: existing bars do not change, and the separate widgets stay.
- The quick settings button at the end of the bar can be turned off, on the Bar page in Settings. It stays on until you turn it off. Without it, `kuma-shell msg quick-settings` opens the panel.
- Attach panels to bar and dock, on the Bar page in Settings. It is on by default, which keeps today's look. Off, the dock, panels, and dock menus are cards with four rounded corners and a small gap around them.
- A 12-hour or 24-hour choice under the calendar (click the clock). The bar, the lock screen, quiet hours, the night light schedule, and the Nostr activity times all follow it. It starts on 24-hour, so the night light schedule no longer shows AM and PM until you choose 12-hour. The login screen stays on 24-hour.
- A Status widget that combines the network, volume, and battery in one button, which opens quick settings and replaces the quick settings button while it is on the bar. It shows when you are offline, when sound is muted, and when the battery is low. Scrolling over its volume icon changes the volume. The battery number always shows, and Icon and numbers adds the volume's. Add it on the Widgets page: existing bars do not change, and the separate widgets stay.
- A quick settings panel, which the button at the end of the bar now opens instead of Settings. That button is now a sliders icon: a gear always means Settings. One click turns Wi-Fi, Bluetooth, Do Not Disturb, or the night light on or off, and the arrow beside each opens its list or options in the same panel. Below are the volume, brightness, and microphone sliders (the volume and microphone icons mute), the power profile, the battery, an All settings button, and the power options. Open it from a shortcut with `kuma-shell msg quick-settings`.
- Use quick settings and Settings from the keyboard. Tab and the arrow keys move, with a clear outline, Enter or Space chooses, and Left and Right move a slider. In Settings, Right goes from the menu into the page. Reordering widgets and pins still needs the mouse.
- The power options include Lock.
- Choose which speakers, headphones, or microphone to use, from the arrow beside its slider in quick settings. The arrow shows when there is more than one.
- A media panel: album art, a progress bar that seeks with a click, play/pause, next, and previous, and with several players open, a list to pick from (#137). A pick lasts until that player closes or a different one starts playing. Web album art loads over https only, while the panel is open, and is kept only in memory.
- The Bluetooth panel shows when a connected device is untrusted (before, only a disconnected one said so) and offers a Trust button on paired, untrusted devices. A trusted device can reconnect without a permission prompt. Devices that are already paired are never trusted without that press.
- Tray apps' own menus open as panels, with submenus, checkmarks, and icons (#136). Right-click an app's icon to open its menu. A left click opens the app, or the menu if the app has only a menu. Apps without a menu work as before.

### Changed

- Koguma previews and plays a set list of common video and sound formats, named in the README. Others show their icon or no preview, and a video whose sound is not on the list plays without it.
- The shell does less in the background: the night light no longer wakes twice a second, and weather is only fetched while its widget is on the bar. Adding the widget back fetches it at once.
- The shell and the other apps start faster and use less memory on GPUs that work with Vulkan, as they no longer load the OpenGL driver too. On an AMD laptop GPU, the shell used about 19 MB less. Without a working Vulkan GPU, they choose a driver as before, OpenGL included.
- The Nostr panel opens on Requests when any are waiting, and on Pair when none are. Opening a pairing link still goes to Pair.
- The lock screen has a new look: a bigger clock, your name, an unlock button, and a lighter wallpaper that darkens only as much as its text needs. Messages no longer move anything.
- Password prompts have a clear title, Cancel and Continue buttons, and a list to choose an account from. They also say when Caps Lock is on.
- Settings is wider, with each page's name beside its icon, and short pages fit their contents. There are 7 pages instead of 11.
- The Widgets and Ordering pages are one Widgets page, which shows what is on the bar in order. Add a widget to the section you choose, drag widgets to reorder or move them, or remove one with its ×. Displays are named, such as Icon and text.
- Settings uses clearer words, such as Gap from the screen edge instead of Offset, and four corner buttons replace TL, TR, BL, and BR. Reload the settings file is on the About page instead of Wallpapers.
- On a crowded bar, the least important text goes before anything is cut off. Window and song titles shorten first, then the System, CPU, memory, temperature, and disk numbers become icons, then other text, with the battery, weather, and date last. Warnings and counts stay.
- The Kuma Updates and Nostr Signer panels fit their contents.
- The dock's tooltips show beside it, centered on their icon, instead of over the next icons.
- A panel wider than its bar opens as a separate card, instead of joining edges the bar does not have.
- Weather is set from its own widget, which shows a cloud until you choose a location. A search lists the matching places with their region and country, and the pencil button changes the location or units. Wind is in mph with °F. The Weather page is gone from Settings.
- The night light's options are behind its arrow in quick settings, with a slider for the color temperature. Its page is gone from Settings.
- Quiet hours and Allow urgent notifications are behind the Do Not Disturb arrow in quick settings and in the notifications panel, whether or not Do Not Disturb is on.
- Urgent notifications stay until you dismiss them. They step aside for a few seconds when others arrive, then come back. Do Not Disturb still decides whether they show.
- Nothing pops up while the notifications panel is open, since new ones show in its list. Urgent notifications and ones that wait for an answer pop up when it closes.
- The notifications panel shows an app's name once for its group, and fits its contents.
- Notifications have a new look: one soft card for each app with its icon, and a red Urgent label on urgent ones. A picture sent as a file, such as a contact's photo, shows on the right instead of replacing the app's icon. Pop-ups match. Apps that send no icon get the one from their menu entry, or a bell if there is none. Pictures sent as raw image data still do not show.
- The launcher always shows its search box. It used to appear only after you typed.
- A message says when an app can't open from the launcher, the dock, or the System panel, even during Do Not Disturb. It used to be only in the log.
- The Widgets page says when a widget shows, for those that can be on the bar but hidden: Keyboard layout, Kuma Updates, Media, System tray, VPN, and Window title.
- Everything you can click on the bar responds across the bar's full height, so with no offset, clicks at the very edge of the screen count. It also shows a highlight under the pointer, except the workspace you are on. Nothing on the bar moves.
- Notifications, Nostr Signer, and Kuma Updates always show a count when something is waiting, so they no longer offer an icon-only display. One set to icon only now shows its count.
- The Notifications icon is a crossed-out bell while Do Not Disturb is on, even with unread notifications.
- Kuma Updates shows a restart icon once updates are ready and only a restart is left.
- Keyboard layout always shows a short code, such as EN, with the full name in its tooltip. Layouts that share a code are numbered, such as EN1 and EN2. It no longer offers an icon-only display.
- The VPN widget is only a dim icon while the VPN is off, and the dim color follows the theme.
- The Window title widget shows nothing on an empty workspace, instead of "kuma". With a panel open, it keeps the title of the last window you used there.
- A tray app with no icon at all shows its first letter instead of a dot.
- The Weather tooltip adds the conditions and what it feels like. The clock no longer has an extra space before a one-digit day.
- The bar and the dock no longer share an edge. The Dock page does not offer the bar's edge, and a dock on it moves to the opposite edge, such as when you move the bar there. The bar stays where you put it.
- The Backgrounds page in Settings is now called Wallpapers. Your settings stay the same.
- The dock has no border, rounds only the corners away from the screen edge, and has a line between pinned and running apps. Clicks at the very edge of the screen reach its apps.
- A dock with too many apps for its edge uses smaller icons, and then scrolls. While it scrolls, the wheel moves the dock instead of switching windows.
- The dock's menu fits its contents. One too long to join the dock opens as a separate card. It used to stick out past the end of a small dock.
- Clicking an app in the dock goes to the window you used last, and each further click to its next one. It used to start from the oldest. A dot shows for each open window, up to three, and a bar marks the app in use.
- Until you change the dock's pins, it shows the first installed terminal (Higuma first), the first installed browser (Zen first), and Koguma, and follows what is installed. It used to choose once, could not choose Higuma or Zen, and kept an empty list if it found nothing. Pins you already have stay as they are.
- The dock shows an app as soon as it is installed. It used to look only when an open window matched no app it knew.
- Apps opened from the dock count toward the launcher's Frequent list.
- The calendar panel shows the time and the full date, and stays the same height from month to month.
- The Quick Settings page is gone from Settings. Its controls are in the quick settings panel, including quiet hours, where you now pick each hour from a list. Mod+S (the kumaOS shortcut) and `kuma-shell msg settings` still open Settings, which now starts on the Bar page.
- Log out, Restart, and Shut down ask before they act, with separate buttons to cancel and confirm. Confirming used to be a second click on the same button, so a double click could end the session. Logging out no longer asks for Enter as well.
- The other panels, notifications, and tooltips match the new look: slightly larger text in a few set sizes, and rounder corners. Tooltips follow the shell's colors instead of always being near black. The lock screen and password prompts have not changed yet.
- The bar has more room between widgets and at its ends, and slightly larger text, at the same height. The clock is bolder, and the media widget's button has a background. Less fits on a crowded bar.
- The media panel is larger, with bigger art, title, and buttons, a thicker progress bar, and rounder corners.
- The on-screen messages for the volume and the laptop's own brightness are one line: an icon, the level, and the number. The others keep their names, and a monitor's brightness keeps its level on a line below.
- Dim text is easier to read. Its contrast with the panel behind it was about 3.6:1 in the default colors, and now it is at least 4.5:1 on panels, insets, and surfaces, in the default colors and in the ones made from a wallpaper. Apps that follow the shell's colors get the new dim text too.
- The media widget has a play/pause button, and shows the title first with the artist dimmed after it. The text is at most 240px wide, and scrolls through once, if it is longer, when the track changes or the pointer arrives. A click on the rest of the widget opens the media panel, and a middle click plays or pauses.
- The media widget and the media keys talk to players over D-Bus instead of running `playerctl`. With the widget on the bar, changes show as players announce them instead of at a check every 2 seconds.
- With several players open, the media keys and the widget use the one that is playing (the one that started last, if several are), or else the one that last played, paused, or stopped. After kuma-shell starts, it picks a paused player before a stopped one until a player is used. They used to leave the choice to `playerctl`.
- With the battery as the only system widget on the bar, kuma-shell reads just the battery every 2 seconds, and repaints for it only when it changes. It used to read the CPU, memory, temperature, and disk too, and the changing uptime and load repainted the bar nearly every time.
- The recording indicator looks only at your own processes, which costs less than half as much per check (0.13% to 0.06% of a core on one laptop). A recorder another user runs no longer shows the dot.
- The power profile no longer needs `powerprofilesctl`, which ran every 5 seconds while the power profile was in use. A change made outside the shell shows right away, with its on-screen message, even without the widget on the bar.
- Device rows in the Bluetooth panel put the name on its own line, with the state and battery under it, so buttons no longer squeeze the name down to a few letters. About seven rows show before the list scrolls, instead of ten.
- The shell follows volume and microphone changes instead of checking for them twice a second, which started two programs each time. It still checks every 30 seconds in case it missed one, or every 5 seconds if there is no speaker or microphone to read. If it cannot follow changes, it checks twice a second as before.
- Bluetooth connections, batteries, and on/off changes show as they happen, without running `bluetoothctl` every few seconds. The shell still uses `bluetoothctl` to make changes, such as connecting or pairing.
- The recording indicator looks for a recorder every 2 seconds instead of every half second, so the dot can appear up to 2 seconds after a recording starts; while one runs, its timer still counts seconds.

### Fixed

- Koguma shows the last frames of a video, so very short clips are not left without a picture. Jumping around in an AVI file no longer resets its time to zero.
- Koguma no longer keeps retrying a thumbnail that can't be made. It tries again when the file changes or you open the folder again.
- Koguma plays more unusual videos and sound correctly.
- Koguma opens quickly on folders with thousands of files in list view. It used to build a row for every file before showing anything, which could take many seconds and gigabytes of memory.
- The bar and wallpaper no longer sometimes appear 2 seconds late after signing in.
- The dock opens once at startup, instead of opening, closing, and opening again. A new account no longer logs an error about its missing settings file.
- Password prompts and the lock screen now wait for the fingerprint reader if kumaUI is still using it for an earlier check. A prompt opened soon after you unlocked with a password could send an empty password, and then stop trying the reader.
- The lock screen can use a separate PAM service for fingerprints, `kuma-lock-touch`, if the system has one. Otherwise it uses `fingerprint-auth`, as before.
- If the system cannot check a fingerprint, the lock screen no longer tries again every 5 seconds. It waits longer each time, up to a minute.
- Password prompts no longer keep sending empty passwords when the system cannot check a fingerprint, or asks for a password after it. They stop trying the reader for that request, and you can still type your password.
- Password prompts no longer give up on a typed password when the system checks for a fingerprint first.
- The login screen shows your username as you type it. It used to show dots, like the password.
- Updated four more libraries that had known memory-safety problems, or a version that was withdrawn for one.
- Updated three libraries with known security problems: two that Koguma uses to preview EPUB and Markdown files, and one that every app uses for web addresses. Koguma did not use the parts of its two with the problems.
- The login screen no longer gives up on a typed password when the system checks for a fingerprint first. It now says that it is waiting for a touch, and how long until it uses the password.
- On the login screen, Enter with an empty password now tries the fingerprint reader. It used to look for the login screen's own fingerprints instead of yours, so it never could. A fingerprint that fails is no longer called a wrong password.
- Backspace works in password prompts.
- With a fingerprint reader, password prompts no longer say "checking…" while they wait for a touch, and changing the account changes whose fingerprint they check.
- Pressing Enter in an empty password prompt without a fingerprint reader no longer sends an empty password over and over.
- Password prompts no longer freeze the shell while they wait for a touch, on systems without polkit's helper socket.
- Password prompts show the system's own reason for refusing a password, such as a locked account, instead of replacing it.
- The lock screen is a real session lock, held by the compositor. It stays locked if kuma-shell crashes or restarts, and the lock screen comes back when kuma-shell does. A display connected while locked is covered too, and compositor shortcuts stop unless they are allowed while locked. Before, a crash removed the lock. Notifications and the volume and brightness messages no longer show while locked.
- Lock and unlock requests that arrive together keep their order, so a lock right after an unlock is no longer lost.
- Panels no longer open while the screen is locked. The launcher used to open over the lock screen, where it could start an app without a password.
- Wi-Fi passwords and launcher searches accept capitals, symbols that need Shift, and accented letters. Only pasting them worked before.
- The session's locked state (`LockedHint`) is right however the screen is locked or unlocked. An idle lock never set it, and a password or fingerprint never cleared it.
- Escape closes a panel as soon as it opens, such as quick settings. Some panels needed a click first.
- Changing the weather location no longer shows the old place's weather under the new name.
- The Do Not Disturb button in quick settings follows quiet hours: it shows when they are on, and a click turns Do Not Disturb off until they end.
- A long window title no longer pushes other widgets off the right side of the bar. It shortens first, and anything that still does not fit is cut off at the end.
- Bar tooltips go away when the pointer leaves the bar, and no longer cover it. The keyboard layout's stays up to date while it shows.
- A window title too long for the bar ends in "…" instead of partway through a letter.
- Icons that were blank now show: Keyboard layout, the arrow on an open group of notifications, and the Nostr backup buttons.
- The Keyboard layout widget works on sway. kumaUI asked sway for the wrong information, so the widget never showed.
- The bar always takes the screen edge, with the dock inside it. At startup the dock came first, so with both at the top, panels covered the bar, and beside a side dock, the bar did not run the full width.
- The dock's menu opens in the right place when the bar is on the same edge or the dock is on a side. A side dock's menu no longer has its text too high, and tooltips no longer cover the menu.
- The shell notices right away when a window or workspace wants attention, or no longer does, on niri. It used to wait until something else about it changed.
- Dock pins stay when an app moves to another folder, its file changes between upper and lower case, or another copy of it is used more. Pins are saved by app ID instead of by path, and existing ones are converted. An app that is not installed stays pinned, dimmed, with Remove from dock in its menu. It used to disappear.
- A dock on the side no longer runs past the space under the bar.
- The dock's highlight and tooltip go away when the pointer leaves it.
- Moving a dock pin one place to the right, or to the end, works. Dropping an app on one that is not pinned no longer pins it.
- The dock matches windows to apps that name their window class (`StartupWMClass`).
- Tray apps that send their icon as an image, rather than by name, show it instead of a dot. One that sends no image, or only a block of color, shows its app's icon when there is one. Tooltips that tray apps send show too.
- The dock's menu joins the dock. It used to open 8px away, with its curves touching nothing.
- Bar widgets with nothing to write beside their icon no longer leave a gap after it: Nostr Signer and Notifications without a count, Bluetooth with nothing connected, and Internet without a Wi-Fi name. The space on both sides of the icon is even now.
- Notifications no longer cut a line of their message in half, and one waiting for an answer shows all five lines it has room for. The height limits assumed a smaller line height than the text had, so the fifth line was hidden.
- Nostr profile picture downloads no longer follow a redirect away from https. The picture's own address already had to be https.
- Scrolling on the bar with a touchpad or a high-resolution wheel no longer takes a step for every small movement. One swipe could skip 20 tracks or move the volume or brightness all the way. A swipe on the media widget now skips one track, one on the volume or brightness moves it 5% for about every 30px, and a wheel still takes one step per notch. Sideways scrolling, which counted as down, does nothing.
- Pairing from the Bluetooth panel says when the device could not be trusted: that step's failure was only logged, or dropped entirely when the command could not run, and the pairing looked complete.
- The Unpair button in the Bluetooth panel no longer also clicks its row, which connected or disconnected the device along with it.
- The shell gives back more memory after a busy panel closes. In a test that opened the Wallpapers page five times with twenty 4K wallpapers, memory peaked at 219 MB instead of 432 MB, and fell to 87 MB instead of 374 MB. To change the limit behind this, set `MALLOC_ARENA_MAX`.
- Notifications that wait for an answer stay until you give one. They used to disappear after 5 seconds, so a Bluetooth request could go unanswered. They now step aside when others arrive and then come back, stay put while the pointer is on them, and wait for Do Not Disturb to end. Clicking the text of one that has no action of its own only moves it to the notifications panel, where its buttons still work.
- Toasts no longer cut off their buttons under a longer message: the toast's surface kept its first height (88px) whatever its content needed, and now grows to fit, up to 220px. Toasts that wait for an answer also show up to five lines of text instead of two.
- Battery warnings no longer start more and more `udevadm monitor` programs. Every power change started another, and one laptop had ten running. The shell now follows power changes itself. It also checks every 5 minutes, or every minute if it cannot follow them.
- Some panels, such as tray menus, no longer open without their background.
- The system tray shows its icons again, and keeps them up to date. It used to show none.

## v0.11.0 (2026-11-23)

kuma-shell 0.11.0
kuma-files 0.8.0
kuma-term 0.6.1
kuma-monitor 0.5.0

### Added

- The settings power row offers Suspend: first in the list, no arming question (the verb is reversible, wake is two seconds), a moon icon, and `systemctl suspend` under it. Locking before suspend is unchanged and automatic: logind announces the sleep, and the shell locks first when lock_before_suspend is on, which is the default. The confirm-row kit gains the immediate-action shape for such reversible verbs.
- kuma-shell's lock screen, polkit agent, and greeter authenticate with the fingerprint reader: the lock screen runs the fingerprint exchange while locked (a touch is enough), the polkit card opens the listener as soon as it appears, so the touch works with no enter first, and typing a password supersedes the listener instantly, and the greeter accepts enter on an empty password field as a fingerprint attempt. Typed passwords are unaffected: password attempts ride the authselect password-only stack when the distro ships it, so an enrolled finger never makes a wrong-or-right password wait out the reader's ~30 s no-touch timeout first.

### Changed

- The audit's fold-later stragglers land (#161): every layer-shell window options builder is one `layer_shell_window` in surfaces.rs (ten sites rode the same skeleton), the greeter's duplicated wayland-sessions test and the launcher's hand-rolled XDG_STATE_HOME chain are gone, one INI walker serves both desktop-entry parsers, and the palette backstop is tied to the shell's built-ins with a test.
- Koguma and Kamuy without a published shell palette (adaptive off, or standalone) show the shell's built-in colors (the Catppuccin-flavored defaults the bar shows) instead of an older gray scheme that matched nothing: the backstop palette had drifted from the shell's own defaults, and the tie test keeps them from drifting again.

## v0.10.1 (2026-11-21)

kuma-shell 0.10.1
kuma-files 0.7.1
kuma-term 0.6.1
kuma-monitor 0.4.2

### Changed

- kuma-term opens http and https links through the desktop portal instead of a raw xdg-open spawn: xdg-desktop-portal first, the activation token handed over so the browser does not steal focus badly, xdg-open behind it.
- The byte formatter is one across the apps: Koguma sizes at a tebibyte and beyond display TiB instead of capping at GiB, zero bytes read "0 B" instead of "0.0 KiB", and kuma-shell's bar disk tooltip gains its decimal.

### Fixed

- kuma-shell's CPU temperature read finds an ARM cpu_thermal chip and the machines whose only cpu sensor sits in /sys/class/thermal, and a hot nvme drive can no longer pose as the CPU sensor on machines without a cpu-named chip.
- Kamuy's per-core bars no longer shift when a core reports no elapsed jiffies between beats.
- Koguma's open-with list no longer offers desktop entries gated to another desktop (OnlyShowIn/NotShowIn, glib's rule), and now sees the flatpak exports and XDG_DATA_HOME applications directories the old scanners missed, so apps installed there appear. When the same app ships from several dirs, the user-local copy now wins the usage tie.
- kuma-term's config color lines accept the bare and 0x-prefixed hex forms (kitty theme files carry them), not only the # form.

## v0.10.0 (2026-11-20)

kuma-shell 0.10.0
kuma-files 0.7.0
kuma-term 0.6.0
kuma-monitor 0.4.1

### Added

- kuma-term speaks shell integration (#114): the terminal taps OSC 133 prompt markers, OSC 7 and OSC 9;9 cwd reports, OSC 9 and OSC 777 notifications, and OSC 7501 program status off the output stream (a new zero-dependency `term-tap` crate, fuzzed by the pty-bytes target alongside the grid parser), new tabs open in the active pane's reported directory, ctrl+shift+z/x jump to the previous/next prompt, and commands report an honest finish. The image-side shell snippets ride a kumaOS handoff.
- kuma-term shows program status in the tab bar (#115, the Program Status Protocol OSC 7501 rev 0.4): a dot on the tab title, attention-first (red failed, yellow waiting-for-you, green finished, foreground busy), with the protocol's lifetimes (a new prompt ends the working and blocked records, done and error survive), hierarchical report ids, and an honest feature-detection reply.
- kuma-term renders styled underlines and OSC 8 hyperlinks (#112): the SGR 4:2 through 4:5 styles (double, curly, dotted, dashed) with SGR 58 underline colors (resolved through the theme and dynamic colors like the foreground), and the program's own hyperlinks as hover-and-ctrl+click spans that outrank text-detected URLs, still gated to http and https at the opener.
- kuma-term scrolls smoothly (#116): wheel notches glide instead of stepping, touchpad deltas track the finger and fling with momentum that decays and snaps to a row; the engine's grid stays integer (the animation slides the paint and reveals the partial row above the viewport straight from the grid), and programmatic jumps (prompt marks, search hits) land directly.
- kuma-term speaks the primary selection (#118): a finished selection lands on it every time (the Linux convention) and middle-click pastes it at the cursor, bracketed and stripped like any paste; the program's own clicks still win when it owns the pointer.
- kuma-term delivers OSC 9 and OSC 777 notifications into the shell's notification center (#113): the same push, queue, and do-not-disturb gate a dbus client's get, over the MSG socket (a `Notify` verb, also exposed as `kuma-shell msg notify <title> <body>` for testing), with the body escaped whole and delivery best-effort (no running shell is a logged miss, never a blocked pump).

### Changed

- kuma-shell reacts to monitor hotplug by event instead of by poll: the compositor adapters report output changes as a session event (niri derives it from workspace changes behind a set-compare gate, sway maps its native output event), the bar and wallpaper reconcile immediately on plug, unplug, or a config change that enables or disables an output, and the 2-second surface watch demotes to a heartbeat that only catches what the event stream misses.
- kuma-shell is multi-monitor for its surfaces: the bar, the wallpaper, and the dock open one layer surface per connected output instead of one for the whole session, and follow outputs appearing and disappearing. Panels, the dock menu, and toasts open on the output they belong to: a bar's or dock's own clicks target that surface's output, the msg verbs and toasts and the OSD target the focused output.

## v0.9.0 (2026-11-13)

kuma-shell 0.9.0
kuma-files 0.7.0
kuma-term 0.5.1
kuma-monitor 0.4.1

### Added

- kuma-shell grows threshold battery notifications and retires the image's battery-watch script: the shell watches udev power_supply events instead of polling, warns at 15% and at 5% only while discharging, warns once per band with replugging re-arming the warning, and warns from the first read when a session opens on a low battery, while machines without a battery stay silent.

## v0.8.0 (2026-11-07)

kuma-shell 0.8.0
kuma-files 0.7.0
kuma-term 0.5.1
kuma-monitor 0.4.1

### Added

- The wallpaper-derived theme gains a flavor choice in Settings: Faithful (what the wallpaper shows) or Vibrant (strong chroma punches through even when it covers few pixels), the palette engine's second flavor that no control could reach before. The choice persists, re-derives the live palette on the spot, and only shows while derivation is on; configs without a flavor line read as Faithful.
- Koguma reads AVIF images, the last image kind with no decoder here: the decode rides the video pane's libav plumbing (libavformat demuxes the HEIF container, libavcodec's AV1 decoder opens the frame), so no new dependency. Grid thumbnails, the peek's glance, and the standalone viewer all render it, the desktop file claims image/avif, and a system whose libav lacks the AV1 decoder honestly keeps the generic icon; an animated avif shows as the still it opens to.
- External monitors that answer DDC/CI get brightness control: the brightness panel probes on open and shows one row per answering panel (its own model name, its own slider), the writes ride ddcutil on their own queue so a slow monitor never stands between a volume press and its write, and the OSD card names the panel the drag meant. A monitor that does not answer simply does not appear; a refusal rolls the slider back and says what refused (the image needs ddcutil and the i2c rule: docs/handoffs/kumaos-ddc-brightness.md).

## v0.7.1 (2026-10-23)

kuma-shell 0.7.1
kuma-files 0.6.1
kuma-term 0.5.1
kuma-monitor 0.4.1

### Changed

- New app icons for Koguma (kuma-files), Higuma (kuma-term), and Kamuy (kuma-term): a shared bear-suite style (ears behind a rounded panel, lavender with navy screens) replaces the previous green marks.

### Fixed

- kuma-shell: an app icon installed in both the user and the system icon trees resolves to the user's copy now: the themed walk consumed its roots in reverse order, so equal-size ties kept the system copy and an icon update landed only when the image's copy moved too.

## v0.7.0 (2026-10-23)

kuma-shell 0.7.0
kuma-files 0.6.0
kuma-term 0.5.0
kuma-monitor 0.4.0

### Added

- The nostr panel gains a Vault tab: generate or import an identity in the panel (secrets ride stdin, never a command line), export a backup (0600, never overwritten), lock and unlock with the inactivity window on show, and destroy with the dry run's cost quoted and an export offered first.
- Koguma reads kumaOS's snapshot store: a clock in the toolbar opens the folder's timeline (newest first), a banner says which moment is on show, browsing inside a snapshot is read-only, and "Restore to live folder" copies back over the live tree through the conflict dialog, so the old file steps aside undoably.
- The bar gains a VPN widget, sibling of Internet: absent when NetworkManager defines no VPN connections, dim when none is up, lit with the connection's name when one is, and the Wi-Fi panel's new VPN section connects and disconnects each defined connection (optimistic flip, rollback on a failed bring-up).
- The session mirror carries the compositor's keyboard layouts: a bar widget shows the live layout once more than one is configured (hidden otherwise, click cycles), and `kuma-shell msg layout <next|prev|n>` switches it, working even with the shell down; niri and sway both speak.

### Fixed

- kuma-greeter: a failed login shows a plain card ("wrong username or password"; a lockout and a nologin denial say so) instead of greetd's raw pam text; the technical description goes to the journal.
- kuma-files: pressing an arrow key in icon view no longer crashes the window when the listing shrank (say, mid cleanup): the horizontal step still counted a partial last row's missing columns and indexed one past the end.
- kuma-shell: the sway adapter dispatches the events it stashed during a reply in arrival order instead of newest-first, so a rapid open-and-close no longer leaves a phantom window in the dock.
- kuma-shell: the audio pass (volume, mic, recording) reads its wpctl probes and /proc walk on the background executor, so a wedged PipeWire costs a poll tick instead of the bar's paint.
- kuma-shell: one NetworkManager read feeds both the saved-wifi filter and the VPN widget's existence gate per network pass instead of two spawns, the NetworkManager watcher folds a connect burst into a single state read, and a machine with no CPU temperature sensor stops re-walking the whole hwmon tree every pass.
- kuma-shell: the bar re-renders with the bar's own config instead of a deep clone of the whole settings document every frame, caches the battery glyph per level (one SVG build per shape, not per frame), borrows the tray items, and rebuilds a panel's drawer silhouette once per shape instead of once per frame; the input region is re-issued only when the drawer rect moves.
- kuma-shell: the launcher and dock scan desktop entries and decode their icons off the UI thread (a re-open paints its grid immediately), batch icon repaints into one notify, and the tray's status fetch doubles as the liveness probe instead of paying it twice.
- kuma-shell: the polkit agent's prompt zeroizes its typed password on dismissal or replacement, and the lock screen's password is scrubbed on every exit path (a NUL byte in the password, no PAM service installed) instead of only the success and wrong-password paths.
- kuma-files: a header-click sort re-sorts the cached listing instead of re-reading the directory from disk, a hidden-files toggle reloads only the visible tab (background tabs reload when activated), and watcher bursts coalesce into one rescan instead of stacking one full listing per event batch.
- kuma-files: the state file saves once per 300ms of quiet instead of one fsync per knob, the sniffs of extensionless files are cached per mtime and size, copies preserve the source's Modified time (a pasted tree sorted by Modified no longer shows the paste time), and moving a file to another filesystem copies it instead of failing with an error.
- Kamuy: the filter saves its state once per half second instead of one fsync per keystroke, and a moving temperature or load average repaints again on an otherwise idle machine (the equal-beat gate now compares the vitals too).
- kuma-term: a window title set or reset by the running program repaints immediately instead of at the next unrelated event.

## v0.6.0 (2026-10-22)

kuma-shell 0.6.0
kuma-files 0.5.0
kuma-term 0.4.0
kuma-monitor 0.3.0

### Added

- Koguma's search gains a content rung: the banner's "names only" chip flips to "names + contents", and files whose bytes carry the query stream into the same result list in batches, each row showing its folder and the first matching line. A content hit stays visible no matter its name, and hidden files follow the hidden-files toggle. The walk is bounded like the name walk and stops the moment the query moves on.
- Koguma's inspector shows directory sizes: selecting a folder measures its tree in the background (regular files only, depth-capped against mount cycles), caches the total keyed by the folder's mtime, and repaints the size row when the walk lands.
- Koguma's listing sniffs unrecognized files by magic bytes: the background listing task reads the first 4 KB of files whose extension says nothing, and the row gets an honest icon and type (an extensionless png shows as an image; a jpeg wearing a .txt name keeps its bytes).

- The terminal speaks the kitty keyboard protocol: a program can ask what keyboard modes are active (`CSI ? u`) and set, push, and pop its enhancement flags (`CSI = / > / < u`), and while it asks for disambiguation the chords arrive as distinct CSI-u escapes instead of collapsing into legacy bytes: shift+enter, ctrl+tab, ctrl+letter reach programs that bind them. Without the push, every keystroke encodes exactly as it always did.
- The terminal zooms at the keyboard: `ctrl+=` and `ctrl+-` step the font a point, `ctrl+0` returns to the configured size, and the program on screen reflows the way a window resize reflows it. The config's own `font_size` never moves, so the next launch starts there.
- The terminal takes a right-click: a small Copy / Paste menu opens at the pointer (Copy dims when the grid holds no selection), and `copy_on_select true` in the config lands every finished selection on the clipboard by itself.
- Kamuy can act on what it watches: the arrow keys walk the table (wrapping, the view following), `ctrl+k` sends the cursor row's process one SIGTERM, and pressing `ctrl+k` on the same row again arms a confirm card whose Enter sends SIGKILL, since a process that ignored the polite ask is killed on purpose or not at all. Group headers and the background summary have no single pid and are skipped. The footer says what was signaled, or why nothing was.
- Kamuy's table remembers its sort and filter across launches, in a small state file under `~/.config/kuma-monitor` written atomically (Koguma's state file shape); a restored sort applies once, to the first table there is to sort.
- The location bar completes as you type, fish-style: the folders extending what you typed suggest as dim ghost text past the caret, Right (or End, already at the end of the line) lands the suggestion into the field, and Tab cycles the matches. Filesystem only, folders only, with `~` kept in the suggestions' form; hidden folders appear only when hidden files are shown. Relative paths in the bar now also resolve against the folder the tab is looking at rather than wherever Koguma was started from.
- The bar shows when the screen is being shared. Niri reports its screencasts first-party, and the shell mirrors them into a sharing indicator beside the recording dot: an amber dot naming the target (output name or window title), a click ending the portal sessions. Sharing and recording are distinct states, not merged; both can run at once.
- Audio files (mp3, flac, ogg, opus, wav, m4a) read like videos in the details pane: the header-only probe gains an audio-only variant and lands a length row, and embedded album art shows in the preview slot when the file carries it (the icon stands in when it does not). Nothing plays and nothing is claimed: audio keeps opening in the system's player, and the panes stay video-only.
- The standalone viewer (kuma-view) renders text files handed to it directly: Quick Look's capped whole-file read and reading pane, shared, with csv rows aligned like the peek's. Binary files still land the failed card. Text stays unclaimed, so double-click and xdg-open keep opening the editor; only a direct `kuma-view notes.txt` lands the text rung.

- Paste in every shell text field: Ctrl+V inserts the clipboard into the launcher query, the Wi-Fi and lock and greeter and polkit passwords, and the settings edits (Ctrl+U kills the line). The audit's #1 polish gap: a 40-char vault password no longer means typing it by hand on the lock screen.

- `kuma-shell msg notifications` opens the notifications panel, the expected pair with the `notifications-dnd` toggle beside it (which keeps its old meaning, on the CLI and on the wire).
- Notification toasts carry their action buttons, and the body's click fires the client's default action (the spec's "default" key) instead of plain dismissal.
- A burst of notifications queues instead of clobbering: one toast on stage at a time, up to three waiting their turn (a longer burst expires the oldest waiting unread), and a client replacing its own notification still updates in place.
- The history panel stacks consecutive notifications from one app under a count header with an expand toggle, so a morning of pings from one app reads as one row plus the newest card.

### Changed

- The terminal's snapshot tracks damage per viewport line: only the lines the grid actually moved re-decode (an unchanged line hands the renderer the same row it painted last frame), so a fast-emitting stream pays one line's decode instead of the screen's, and the paint buckets its selection and search washes per row instead of filtering every span against every row.
- Koguma's file operations can be stopped: a Cancel button sits in the footer beside the progress line while an operation runs, and the stop lands between files, between directory entries, and between copy chunks, so even a 50 GiB paste answers within a beat. Everything that already landed stays and undoes; a cancelled copy takes its partial destination back out (a replaced target's original goes back over it, as on any other failure).

- Koguma sorts names naturally: digit runs compare as numbers, so file2 sits before file10. The list also gains a Type sort key and column (folder, image, text, video, audio, archive, and friends), ordering by the full mime with a natural-order tiebreak.

- The tray went signal-driven: item snapshots ride the item's own SNI update signals (and bus departures reap items as they exit) instead of a 2s property re-poll of every item, with a 60s heartbeat sweep standing behind the signals as the silent-item fallback. A pixmap whose bytes hash to the tile the last read already converted is no longer re-converted per read.
- Smaller per-render and per-pass costs from the same audit: a slider drag against a wedged PipeWire coalesces the queued audio writes into the newest value instead of replaying every intermediate one, the CPU temperature sensor is resolved once and re-probed only when it stops answering, the wallpaper view resolves its path once per settings change instead of statting per render (its per-render logs demoted to debug), and the bar borrows each section's widget list instead of cloning it per render.
- The shell's network state (online, connected device, ssid, wifi radio) rides NetworkManager's own D-Bus signals instead of spawning nmcli three times every two seconds: the watcher listens once on the service-wide signal stream and recomputes the state from properties on each event. Zero fork/execs at idle for the network read. The nmcli poll stays as the fallback seam and keeps owning the Wi-Fi panel's access-point scan.
- The sysmon poll split its one serial pass into per-subsystem passes: each reads on its own cadence, gated on its own consumers. The fast audio/brightness pass (the OSD's and the keybinds' feedback path) no longer queues behind network, Bluetooth, and media scans; the network and Bluetooth state now poll on slow clocks (10s and 5s) instead of every 2s, panel-driven scans (streams, AP list, paired devices) run only while their panel is open, and a pass with no consumer at all idles to a cheap heartbeat instead of running for nobody. The Wi-Fi AP scan no longer fires while the Bluetooth panel is open, which was riding the old shared gate by accident.
- The OSD cycles when one tick changes several channels: each changed card gets its own turn on the stage (volume leading) instead of every change but the loudest being dropped, with the waiting line capped.
- The settings panel reopens on the page a person left, instead of always leading with Quick.
- The calendar's month and weekday names follow the system locale (the bar clock's date line already did).
- Wi-Fi and Bluetooth rows press like every other row: click, not mouse-down, and the media widget shows the pointer cursor (it plays and pauses on click).

### Fixed

- The idle watcher's screen-off blanked monitors only on niri: it shelled out to `niri msg` regardless of compositor, so sway sessions (explicitly supported) went dark-never, silently. The blank now routes through the session adapter seam like the focus commands (niri's power-off action, sway's `output * power off`), and a compositor with neither socket logs the gap once instead of failing mute every timeout.

- The session mirror now backs off when its compositor socket dies instead of retrying on a fixed three-second clock forever: the retry ladder climbs to a one-minute ceiling (a permanently dead socket logs ~1,400 lines a day instead of ~28,800), and an attempt that stayed up a minute resets it, so a compositor restarting on a human timescale still reconnects in seconds. Each attempt also runs on its own named thread (its blocking socket reads no longer occupy a background-executor worker), and niri's event reader now carries the same 2 MiB line cap sway's has, so a broken peer cannot balloon the line buffer without limit.
- Selecting everything in a directory and pressing Delete could kill Koguma: the trash emptied the listing while the view's virtualized window still started rows past its new end, and the render's slice panicked the process (which reads as the window closing). The window clamps to what the listing actually holds now; a scrolled icon-grid reproduction and the plain mass-trash sequence are pinned by tests.
- Forget network and unpair device confirm before they fire: the trash icon arms (label swaps to the question, self-disarms in 5s, the kit's arm-then-confirm shape), the second click acts. The updates panel's Restart now wears the destructive styling it always should have.
- The lock screen no longer blames every PAM failure on the password: a rejection still reads "wrong password", but a machine failure (broken PAM config, expired account, missing service) shows PAM's own text, with the full chain in the journal. The password field also shows a caps-lock hint while caps lock is on.
- Esc inside an inline edit field cancels the edit only: the Wi-Fi password prompt and the weather location edit no longer close the whole panel with the cancel.
- Clearing the history now tells clients: every cleared entry emits its NotificationClosed (reason 2) instead of leaving the sender hanging on a signal that never comes.
- Invoking a notification action no longer emits NotificationClosed twice.
- The platform's plain niri exchange no longer trusts the socket forever: a generous default timeout (10s) bounds a stuck peer, and reply lines are capped at 1 MiB, so a broken niri cannot balloon the buffer. Callers that install their own tighter timeout are unchanged.
- Config and state records (`write_atomic` and everything riding it: the shell's settings and updates state, Koguma's browsing state, marks, recents, and default-app choices) are fsynced before the atomic rename and land 0600: a power cut can no longer leave a renamed record empty, and where-you-are and what-you-browse data is no longer world-readable.
- Untrusted image decodes carry strict dimension and allocation limits (16K×16K, 64 MiB): a hostile oversized PNG in any browsed directory or wallpaper folder no longer spikes a gigabyte and a half of memory per decode.
- The greeter and the polkit agent match the lock screen's password hygiene: the greeter's render never clones the secret (a masked count feeds the field) and both zeroize the password once the attempt's last consumer is done, so a failed login leaves no fresh heap copies behind.
- A corrupt or torn config.toml no longer risks permanent loss: the boot load backed by defaults now backs the unreadable file up beside itself (`config.toml.invalid-<timestamp>`) before the next settings commit writes defaults over it.
- Bar widgets the sysmon full pass feeds (internet, bluetooth, media, power profile) rendered empty forever unless a sysinfo widget was also placed: the pass's run gate checked only the sysinfo five, while the same pass was their only data source. The gate now covers every fed widget, and the recording indicator no longer depends on it at all: its /proc read rides the fast pass directly (in-process, the pgrep subprocess dropped).
- Koguma's "Open Terminal Here" found no terminal on kumaOS: the candidate ladder named `$TERMINAL`, `xdg-terminal-exec`, and eight emulator binaries, none of which the image ships. kuma-term now sits right after `$TERMINAL` in the ladder.
- Directories on gvfs-FUSE mounts (samba, sftp) refresh when files change on the remote side. The bridge delivers no inotify events for remote writes, so such a listing stayed stale until F5 or a navigation; the idle tick now polls the directory's mtime and rescans on movement. A remote append to an existing file moves no directory mtime and still wants F5.

## v0.5.2 (2026-10-21)

kuma-shell 0.5.2
kuma-files 0.4.3
kuma-term 0.3.3
kuma-monitor 0.2.3

### Changed

- Release cuts commit before they build: the stamp in every installed binary now names the commit the tag names, where v0.4.1 and v0.5.1 both shipped the parent commit's stamp and needed a manual rebuild at the tag before kumaOS could pin (version, sha). release.sh asserts all five installed siblings answer the release commit's sha and that the lock did not move after the commit, then tags.
- The dev build writes the staging siblings beside the binaries, not only the session copies: kumaOS's compose stages the three .desktop entries and three icons from beside the running kuma as the release variant (@BIN@ to /usr/bin), and build.sh now refreshes those six files on every build, so a packaging change cannot leave the image's copies silently stale (the stamp gate checks binaries only).

## v0.5.1 (2026-10-21)

kuma-shell 0.5.1
kuma-files 0.4.2
kuma-term 0.3.2
kuma-monitor 0.2.2

### Changed

- The build installs kuma-greeter next to kuma-shell: binary only, no menu entry or icon (greetd runs the image's copy at login), so `--version` and the headless rehearsal scripts answer for the build they were run against.
- The sysmon full pass (the cpu cores, loadavg, temp, disk, and battery scans) runs only while a widget that feeds it is placed on the bar; with none placed the pass is skipped instead of running for nobody. The lighter AV pass stays unconditional: the OSD reads volume, mic, brightness, and the power profile with no widget placed.
- The clock's date faces follow the system locale the way the time follows the system zone: `LC_ALL`, then `LC_TIME`, then `LANG` picks the vocabulary, and weekday and month names render in the user's language (English when none is set or known, which is what the faces printed before).
- The dock stops rescanning the applications directories after three fruitless rounds for an unchanged set of unmatched windows: one bare-terminal window used to cost a full applications-dir walk every 5 seconds for the session's whole life. A changed or cleared set resets the counter, so an actually-installed app still gets its scan.

### Fixed

- The wallpapers page no longer misreads a remote file URI as a relative path: a folder picker on a mounted or remote location answers `file://otherhost/wallpapers`, and the page stripped only the scheme, reading the rest as `otherhost/wallpapers` relative to the shell's working directory. A remote answer now points at nothing, and the folder stays unset.
- The launcher's usage record writes atomically now: a crash mid-save could tear the usage JSON, and the launcher read the wreck as "no usage" and rebuilt the ranking from nothing. Every state and config record in the shell lands through the same temp-file-plus- rename write.
- A subprocess that backgrounds a pipe-holding grandchild (`sleep 999 & echo hi`) no longer wedges the poll that ran it forever: the shared bounded read (nmcli, bluetoothctl, wpctl, playerctl, widget sources) kills the whole process group at its deadline and caps what it captures, where the old reads waited on every writer of the pipe.
- A custom widget icon naming a file the widget directory does not hold falls back to themed resolution by stem: `bell.svg` now renders the theme's bell instead of nothing (the themed index keys are file stems, and the extension used to ride along).
- The monitor's disk widgets under-reported throughput and totals by exactly 512x: /proc/diskstats counts sectors, and the parse handed the raw sector counts down as if they were bytes. The parse grows them to bytes now, so the disk view's rates and the per-device sums read like every other byte figure.
- The monitor's per-process memory assumed a 4096-byte page when it grew /proc statm's page counts to bytes: on 16 KiB and 64 KiB page kernels private memory under-reported by the page-size ratio. The page size comes from the kernel now, read once.
- Night light on a compositor without the gamma protocol parks its thread after one error line instead of logging the same error every 5 seconds.
- The night-light schedule window follows DST: the local UTC offset was sampled once per process and kept forever, so the window sat an hour off after every transition. It re-samples at least every ten minutes.
- A healthy gamma control resets its rebind backoff, so a later transient failure retries in a second instead of inheriting the minute a long-ago permanent failure had backed off to.
- A failed app launch keeps the launcher panel open: activate and the mouse click closed the panel regardless, dropping the user's query along with the error.
- Wi-Fi network names containing a literal colon render and match correctly in the network panel: `nmcli -t` escapes colons as `\:`, and the panel split on every colon, both for the saved-network list and the device status line, so `My:Net` showed as `My\:Net` and never matched its own saved connection. Both paths go through the same unescape the scan list uses.
- Desktop files with `[Desktop Action]` sections no longer vanish from the greeter's session picker: a section header fell into the key=value arm, and its missing `=` aborted the whole file. Other section headers close the entry section now, and a stray line without `=` is skipped instead of fatal.
- The themed-icon index walk survives a symlink cycle in an icon tree: a stray `ln -s .. loop` walked forever under the index lock and froze the shell at the next icon resolve. Directories are canonicalized before they stack, so honest symlinked theme directories still walk and cycles stop.
- A slow wallpaper decode can no longer clobber a newer wallpaper choice: the decode adopted whatever path was current when it finished, so a quick A then B then A swap could leave A's pixels pinned under B, and a decode that lost the race pinned its tiles in the atlas unused. Adoption is gated on the path still being the one wanted; a losing decode releases its tiles.
- The weather widget fetches at startup instead of one poll interval after it: a cached location showed an empty widget for up to a quarter hour after every boot.
- Notification urgency reads the spec's wire form now: a byte in the hints (0 low, 1 normal, 2 critical). Only the legacy string spelling was understood, so every spec-compliant critical notification rendered as a normal one.
- A toast replaced by a newer notification emits the Closed signal (the expiry shape) for the notification it replaced: the client that sent it used to wait forever on a signal that never came.
- Reloading config from the settings page no longer replaces the running settings with defaults when the file fails to parse (a hand edit with a typo), and no longer writes those defaults over the file: the reload keeps the running settings and says so in the log, because destroying the config at the one moment it is being edited is the worst possible answer to a typo.
- Koguma's rename no longer silently overwrites an existing file: rename(2) replaces its destination, so committing a name that already exists destroyed that file with no dialog and no undo. The rename now refuses, keeps the editor open, and says so.
- A Koguma replace-copy no longer destroys the destination when the copy fails midway: `fs::copy` truncates the target before the first byte moves, so a full disk or an unplugged drive used to leave a good file replaced by a partial one whose undo could only delete the wreckage. The old target now steps aside first (the move's shape) and the undo puts it back instead of deleting the copy.
- A Koguma replace-copy aimed at a directory is an honest error instead of a silent merge: the conflict dialog only offers Replace for file-onto-file, so a directory landing between plan and run used to overwrite same-named children with no prompt.
- A Koguma cut survives a refused or skipped paste: the clipboard was cleared before the queue even accepted the plan, so a paste refused because another operation was running (or a conflict resolved as Skip for all) destroyed the cut and nothing moved. The clipboard now dies only when the queue accepts the plan.
- The session mirror no longer logs an error, repeating on every reconnect timer, for a session event stream that ended cleanly: a clean end is a warning about the retry, not an error.
- The greeter recognized a version flag anywhere in its arguments: a headless rehearsal command spelling `-V` in a later position printed the version line and exited instead of logging in. It is a first-argument flag now, like every binary in the family.
- Long widget text (a media title, a custom widget's script line) ellipsizes inside its section instead of shoving the neighbors off the bar, and all three bar sections clip overflow at their edge the way the center section always did.
- The battery widget clamps its label and tooltip to 100% the way its icon already clamped, so a nonstandard driver reporting above-full cannot render a nonsense "150%".
- The brightness tooltip reads "Brightness unknown" when its reading is missing, the way every other widget's unknown state reads, instead of a stale-looking "Brightness: 0%".
- A Wi-Fi network that broadcasts no name (a hidden SSID) tooltips "Wi-Fi: connected (hidden network)" instead of an empty name.
- The terminal's ctrl+click opener only sends `http` and `https` URLs to `xdg-open`, whatever the pty printed: a `file://` span is link-shaped text now, not one click away from executing a local `.desktop` file.
- An OSC 52 clipboard-write flood can no longer hold the keyboard past one deny window: while a prompt is up, further stores are ignored instead of re-arming its timer.
- Two defensive bounds on remote-data paths: a palette index beyond the color table resolves to a theme color instead of panicking, and a ragged cursor cell skips its bake instead of panicking the paint.
- A Koguma move that replaces its target no longer destroys the destination before the move is guaranteed: the old target steps aside and comes back if the rename fails (a cross-filesystem move used to report failure with the destination already gone).
- A Koguma paste that fails partway keeps the undo records of the steps that did complete, so the files moved before the conflict stay undoable.
- Koguma's compress passes file names after `--` for both tar and file-roller, so a downloaded file named like a flag (`-foo`) is archived as a file instead of being parsed as an option, and a failed compress removes the partial archive that would have made every retry fail on "already exists".
- Copying a FIFO or other non-regular file is an honest error instead of a queue wedged forever on a read with no writer, and a directory copy into a mount cycle stops at a depth cap instead of overflowing the stack.
- Koguma's unmount (`gio mount -u`) is bounded at 30 s, so a dead network mount costs a status message instead of a silent wait.
- The single-instance activation socket is created owner-only (0600): with no `XDG_RUNTIME_DIR` the `/tmp` fallback used to leave it world-connectable.
- Koguma skips paths containing raw newlines when saving its state (the line-based format used to tear such a record and silently drop the tab on the next launch).

- A widget manifest's `interval` can no longer crash the shell: nan, a negative, or an overflowing value is a default interval, not a panic on the main thread at boot or on re-discovery.
- A widget's output run is bounded in memory as well as time: stdout is capped at 64 KiB, and a source that backgrounds a pipe-holding grandchild (`sleep 999 & echo hi`) is killed by process group at its deadline instead of wedging the widget's updates forever.
- A widget directory whose `widget.toml` is not a regular file (a FIFO) or is abnormally large is a rejection, not a blocked or byte-hungry discovery pass, and a widget's `click` line no longer inherits the shell's stdout into the journal.
- The msg socket is created owner-only (0600) instead of trusting the runtime directory's permissions, the CLI client bounds its wait and its reply line like the server bounds its peers, request lines are serialized by serde (a URI with a raw control byte no longer tears the line), and a connected-and-silent peer now costs a half-second wait instead of two.
- `bluetoothctl trust` joins its sibling verbs under `timeout`, so a wedged bluetoothd cannot pin the Bluetooth panel busy forever; the nostr mint CLI gets the same 15 s bound.
- Weather and avatar downloads are size-capped (`--max-filesize`), and the avatar is https-only: a broken mirror or a hostile profile field can no longer stream gigabytes into memory or onto disk.
- Night light's one-time `date +%z` read is bounded and no longer panics on empty output.
- Settings, the updates staged flag, and Koguma's state file are written through a temp file and renamed into place: a crash or power loss mid-write tears the temp file, never the config or state the next launch restores from.
- The lock screen no longer accepts any password when a PAM service's stack file exists but carries no `auth` rules (an empty or comment-only `/etc/pam.d/kuma-lock` from a truncated deploy is an empty stack, and an empty stack succeeds): such a service is now skipped like a missing one, and the chain's fall-through still rejects.
- The greeter answers echo-on (visible) PAM questions with an empty string instead of the password, matching the polkit agent's rule; a login module that asks echo-on can no longer echo or log the password.
- Lock-screen password buffers are scrubbed from memory when an attempt, a lock, or an unlock clears them, instead of being left in freed heap for a core dump or swap to recover.
- The polkit helper runs under `timeout -k 5 30`: a helper that hangs and ignores SIGTERM no longer pins the polkit card on "checking..." until the shell is restarted. (Also fixes the stale comment that claimed the setuid helper fallback was not implemented.)
- The greetd socket read is bounded (30 s per exchange): a wedged greetd surfaces as an auth error instead of a greeter stuck on "signing in..." forever.

## v0.5.0 (2026-10-21)

kuma-shell 0.5.0
kuma-files 0.4.1
kuma-term 0.3.1
kuma-monitor 0.2.1

### Added

- `kuma-greeter --version` prints the version line the other apps print, so the upgrade path can pin the greeter's build like the rest of the family.
- Night light's schedule says Always or Scheduled out loud: a segmented switch names the two states the backend always had (Always was reachable only by leaving an endpoint unset, which the dropdowns never showed), Always dims the dropdowns and remembers for the session the times you left, and Scheduled from nothing lands on 9:00 PM to 7:00 AM.
- **User-made widgets.** The bar learns scripts: a widget is a directory (`widget.toml` plus the scripts and icons it names), dropped into `~/.config/kuma-shell/widgets/` or installed from the system pool by the settings page's Available-to-install section. Customs list beside the built-ins, same toggle, same pills. Plain-text stdout is the label, the Waybar custom-module JSON (`text`, `tooltip`, `class`) is the upgrade path, empty output hides the widget; `interval` and a `click` line live in the manifest, and the mode pills and drag ordering work as they do for built-ins. A manifest SVG paints as a glyph in the widget's color, a raster paints as-is. The config follows the filesystem: deleting a widget's directory prunes its placement live, and a reinstall starts from the default position.
- **Kuma Updates chip.** A built-in bar widget (on by default, right cluster) fed by `kuma update --check --json`: icon and moved-package count, hidden while the base is current, accented when security updates are among them. Clicking it opens a panel listing each package with its version change, a severity glyph (critical through low), and an Update now button that stages via polkit; checks run at boot and then every four hours, unprivileged. While the apply runs, the panel shows the build's actual step lines, and a staged result grows a Restart now button while the chip drops its accent (the accent means work waiting on you); the staged result survives a shell restart (a small state file beside `config.toml`, stamped with the boot id of the apply, retired by the reboot into it), so the panel never asks for a second build of the same stage. `kuma-shell msg updates` toggles the panel, the same road the memory probe drives. It probes for the `kuma` CLI at boot, and on anything that is not kumaOS it stays out of the bar, the scheduler, and the settings list entirely: there is nothing to drive. A dismissed password dialog reads as a cancellation, not a failure, and the apply button stands down while a stage waits.

### Changed

- The nostr signer's panel opens on the asks when asks are pending, instead of on whatever tab was last chosen: the thing waiting on a decision outranks the memory, and the remembered tab returns once the queue is clear. A riding nostrconnect:// offer still lands on Pair, as does onboarding.
- The mode pills are per widget, named by the registry. The clock's dial is date+time / time / date (and its default face now shows the weekday and month beside the time), the count chips drop bare text (a chip that reads "5" with no subject is noise), the apps button is icon-only (an action, not a readout), and workspaces and tray have no dial at all. A stored mode outside its widget's dial clamps to the default at load, in memory only: the file stays the portable record.

## v0.4.1 (2026-10-19)

kuma-shell 0.4.1
kuma-files 0.4.1
kuma-term 0.3.1
kuma-monitor 0.2.1

### Changed

- The mode pills are per widget now: the registry names the dial each widget offers, instead of every widget getting icon / icon+text / text. The clock's dial is date+time / time (its shipped face carries the compact day beside the time), the count-bearing chips drop the bare text that read as "5" with no subject, the apps button is icon-only, and the workspaces and tray rows have no dial at all. A config naming a mode a widget does not offer clamps to that widget's default at load, in memory only.
- Idle cost, all four apps: the shell's bar no longer repaints on a sysmon, tray, or vault poll that found nothing moved, and a wedged PipeWire can no longer stall the shell's poll for the session (the volume and stream reads ride timeout now, and the vault widget's poll backs off to a minute when nothing answers). Kamuy skips its repaint while an equal beat applies and while the window cannot paint. Koguma's listing is windowed to the viewport: a directory with tens of thousands of entries builds the rows and cells on screen instead of all of them every frame, renders from a shared snapshot instead of deep-cloning every entry, memoizes the filter order per keystroke, and lands epub chapters without recopying the chapters before them; a rescanned directory reads its listing off the UI thread. kuma-term coalesces a pty output burst into one repaint, and its row cache can no longer be wiped by one scroll burst.

- kuma-term: OSC 52 clipboard writes now ask like kitty's, a small card at the prompt with a content preview, y to allow, n or escape to deny, where before any output reaching the screen could silently rewrite the clipboard. The card denies itself after ten seconds, so an unanswered prompt never holds the keyboard hostage. URLs open on ctrl+click, matching kitty, alacritty, and gnome-terminal; the underline and pointing-hand cursor only show while ctrl is held, and a stray plain click no longer fires the browser.

### Fixed

- kuma-files: epub internals are bounded now, so a hostile or oversized book cannot own the RAM: each zip entry stops reading at 32 MiB, the glance text chain stops at a budget with a marker, and a chapter entity split across a multi-byte character no longer panics the scanner. Archive extraction, compression, and the PDF page-count and preview tools ride `timeout` as well, so a wedged child cannot hold the op queue forever, and a corrupted state file restores at most 32 deduplicated tabs.

- kuma-shell: every subprocess read the poll and panel paths make (volume, media, network, bluetooth, power, brightness, the nostr CLI) is bounded by `timeout` now, so one hung CLI costs seconds instead of a subsystem's updates for the rest of the session. The sway and greetd readers also refuse to allocate what a length prefix alone claims, the greeter's auth exchange is capped, and a workspace name with a quote can no longer break out of the sway command it rides in.

- kuma-monitor: one unreadable sensor entry under /sys/class/hwmon no longer wipes out temperature discovery for the whole session; the entry is skipped instead of aborting the search.

- kuma-term: pasting clipboard text that carries the end-of-bracketed- paste marker no longer hands the shell a command to run; the markers are stripped from the payload. Input writes also moved to a writer thread: a large paste into a program that is not reading (a stopped job, a wedged ssh) used to freeze every tab on the UI thread's blocking write.

- kuma-shell: joining a Wi-Fi network no longer puts the network password on nmcli's command line, where any process could read it in /proc/<pid>/cmdline for the whole connect; it rides a 0600 file in the runtime directory through nmcli's passwd-file. The polkit PAM helper exchange and the per-device bluetoothctl reads are bounded by timeout now, so a hung PAM stack or device cannot pin a worker thread (and an unreaped setuid child) forever.

- kuma-term: a tab whose shell is gone no longer crashes or freezes the terminal. An orphaned background process holding the terminal kept its reader alive after the tab closed, and its events indexed a removed tab (a panic) or landed on the tab that slid into the old slot; events are routed by session identity now, and closing a tab whose child ignores SIGHUP waits for that child on a reaper thread instead of the UI thread, so every tab no longer freezes with it.

- kuma-files: extracting a short-named archive (say, a file called `1.tgz`) crashed with an arithmetic underflow in the folder-name computation, and names like `abc.tgz` extracted into the listing directory itself; the extraction now strips the suffix that actually matched.

- kuma-shell: the keybind socket could be wedged or drained by one local peer. The listener read request lines with no timeout and no length ceiling, so a process that connected and sent nothing (or bytes without a newline) hung every keybind verb until the shell restarted; reads are bounded in time and in size now.

- kuma-shell: the session mirror survives a dead compositor stream. A dropped socket, a restarting compositor, or a reshaped event payload used to end the mirror for the rest of the session (frozen workspaces and window titles until the shell restarted); the stream now reconnects after three seconds, and an event it cannot parse is skipped with a journal line instead of costing the stream.

- kuma-files: Koguma's listing scrolls with the wheel again. The row wrapping the sidebar and the folder column had no min-height floor of zero, so it grew to the folder's full content height instead of the window's: the listing never overflowed and a folder with more files than fit the window had no way to reach the rest.

- kuma-files: folders render in full now. The old 200-entry render cap hid everything past entry 200 even with scrolling working (the icon grid queues thumbnail decodes only for the viewport's neighborhood, so a huge folder no longer queues a decode per cell), and the keyboard cursor (arrows, Home, End) brings its row into view.

## v0.4.0 (2026-10-17)

kuma-shell 0.4.0
kuma-files 0.4.0
kuma-term 0.3.0
kuma-monitor 0.2.0

### Added

- kuma-monitor: Kamuy is single-instance now, the family's convention: launching it while it runs hands a bare poke over the activation socket and exits, and the running window comes forward instead of a twin. The socket itself (the handoff, the stale-socket recovery, the activation pump) graduated into kuma-platform, Koguma's same machinery keyed by app id; Koguma rides it unchanged.

- kuma-term, kuma-files: Higuma and Koguma wear the family's titlebar now, the one Kamuy piloted: the drag region, the centered name (Higuma is the terminal's display name; the binary and app id stay kuma-term), and the minimize, maximize, and close buttons the compositor backs.

### Changed

- kuma-term: Higuma's titlebar now sits one step above the terminal background instead of wearing it outright, pulled toward the theme's own foreground so a pasted kitty theme dresses the bar too. This is the bar treatment Koguma and Kamuy already use, and it reads as a distinct strip on desktops without the wallpaper palette. Nothing to do differently; the lift follows your theme either way.

- kuma-term, kuma-files, kuma-monitor: the titlebar now folds away while the window is tiled and returns when it floats; fullscreen and maximize report the same way and fold too. Nothing to do differently.

### Fixed

- kuma-shell: the settings Ordering page now lets you reorder widgets in every section, left and center included; before, the right column claimed every drop. gpui delivers drag-move events to all three columns' handlers on each move regardless of hover, and the rightmost handler ran last, so it kept overwriting the insertion preview. Each handler now only answers when the cursor is inside its own bounds.

- kuma-files: overwriting an image in place (same path, new contents) now refreshes Koguma's grid thumbnail on the next paint; before, the in-memory thumb cache keyed by path alone and served the old decode until the app restarted. Each cached thumb now carries the mtime it decoded from, the same stamp the disk cache's key already had.

- kuma-shell: the polkit agent's auth prompt now survives polkitd restarts and registers for the logind display session instead of trusting the inherited `XDG_SESSION_ID`, which carries greetd's stale session id for user services; before, one polkitd restart left the machine with no working polkit prompt until the shell restarted.

## v0.3.0 (2026-10-12)

kuma-shell 0.3.0
kuma-files 0.3.0
kuma-term 0.2.0
kuma-monitor 0.1.0

### Added

- **Koguma's Quick Look plays videos.** Opening a video now runs the file through libav in-process (the same decoder Celluloid uses) and presents it frame by frame instead of cycling a short silent loop. Sound plays too, through the sound server (PipeWire's pulse-simple entry point, dlopen'd; systems without it play muted), and the video syncs to the audio clock. Space pauses and resumes a playing clip, and replays one that ran out. The transport lives in a footer strip under the video, the players' convention: elapsed time, a full-width seek bar (click or drag), total time. The Quick Look header slims down to the name, one dim glance (position in the listing, then the file's own facts), the pager, and two buttons; the key-hint line is gone. The keys modal opens with F1 or the header's ? chip (it now also covers Quick Look's rungs), the volume and seek keys stay: J/L seek by ten seconds, +/- steps the volume, M mutes; F11 fullscreens the window while a video is up and escape unwinds it before closing the pane. The standalone viewer plays videos too, with the same engine and the same transport: `kuma-files clip.mp4` opens a playing surface, and the desktop file now claims `video/mp4`, `video/webm`, `video/x-matroska`, `video/quicktime`, and `video/x-msvideo` (audio files wait for the viewer's audio pane and stay with Celluloid). Decode attempts VAAPI hardware first and falls back to software wherever the driver is missing; `KOGUMA_NO_HWACCEL=1` forces software for A/B checks.

- **Koguma renders SVG files.** The grid shows a true-color thumbnail (rasterized in-process at the fit size, so small icons stay crisp), Quick Look glances them, and the standalone viewer opens one with zoom and rotate, the arrows walking sibling SVGs. The desktop claim `image/svg+xml` moves to Koguma, so Enter, double-click, and `xdg-open` all land in it. avif stays unclaimed; it is the last kind with no decoder here.

### Fixed

- **Apps installed mid-session get their icons without a shell restart.** The shell's icon index walked the XDG icon roots once per process, so an app installed while the shell ran (a flatpak, say) resolved no icon in the dock and launcher, and the dock showed its window as a raw entry with the app_id for a label. A named lookup that misses now re-walks the trees when they changed underneath (rate limited to one walk per 5 seconds), and the dock rescans the desktop files when a window matches nothing.

## v0.2.0 (2026-10-10)

kuma-shell 0.2.0
kuma-files 0.2.0
kuma-term 0.2.0

### Added

- **Everything reports its own version.** All three binaries answer `--version` and `-V` with the crate version plus the commit build.sh stamped in (`kuma-shell 0.2.0 (gaab28b8)`); the shell also takes it as a CLI verb, before any session, running instance or IPC, and logs the same line at boot. A build without the stamp falls back to `unknown`, so a plain cargo run still prints. A bug report now pins an exact build, and Koguma's places sidebar signs off with the same tag.

- **The shell's settings gain an About page.** Name, version tag, the host distro read from os-release's `PRETTY_NAME`, and links to the repo and the issue tracker (info.svg joins the icon set). Nothing to configure; the page is static on purpose.

### Changed

- **Koguma's keybinding cheatsheet is a modal.** The sidebar's collapsible Keys block became a Keybindings button that opens a two-column card; escape, the ×, or a click outside the card closes it, and while it is up the key dispatcher ignores everything else. Every hint row was re-checked against the dispatcher and regrouped by task (cursor moves, clipboard, tabs, view, zoom). The saved-state `keys=` line is gone: old state files read it as unknown and drop it silently, so nothing to migrate.

- **Koguma's Network section always shows.** Connect to Server moves into it as the always-present tail row (the plus.svg affordance), so the section is the entry point even with no mounts to list; section rows indent slightly under their headers.

## v0.1.0 (2026-10-09)

kuma-shell 0.1.0
kuma-files 0.1.0
kuma-term 0.1.0

The first release: eight days from an empty repo to the whole desktop. Everything here is new; a reader on kumaOS picks all of it up through the image's kumaui pin.

### Added

- **The desktop is kuma-shell.** One process paints the bar and its widgets, the launcher, the drawer panels, the OSD cards and the settings panel, all layer-shell surfaces on the vendored gpui. Bar widgets are placeable and toggleable from the settings' Widgets and Ordering pages, geometry applies live, and the dock pins favorites beside running windows on its own surface. niri's keybinds drive the shell through `kuma-shell msg` verbs (volume, brightness, media, launcher, notifications) that prefer the socket and fall back to wpctl and brightnessctl standalone.

- **The theme derives from the wallpaper.** The shell extracts a palette from the wallpaper and publishes it to the runtime dir; Koguma reads it opportunistically and recolors on wallpaper changes, with an accent picker for the times the extraction guesses wrong. Wallpaper rotation rides a slideshow with quiet hours.

- **Session state is compositor-neutral.** The workspaces, window title and dock read a session mirror with niri and sway adapters (ADR-0012), so the shell runs end to end on sway, and the displayless smoke exercises the whole surface lifecycle headlessly.

- **The system monitors are widgets with detail panels.** Memory, cpu temperature, disk, microphone and the power profile poll behind an adapter seam; the volume panel carries per-app rows; battery, bluetooth, internet and weather panels hang under the bar with geocoding and a forecast. Audio and brightness changes ride a serialized request queue, and OSD cards name whichever change a key or an outside tool made, do-not-disturb and power profile included, with quiet hours folding into the DND card.

- **The desktop locks, and the greeter is kuma's own.** The lock screen takes logind's Lock signal on every display at once, one shared password field, PAM through a chain that skips uninstalled services (ADR-0008); the idle timeouts live in the settings panel. kuma-greeter speaks greetd, discovers Wayland sessions, and rides the same gpui build as the shell, showing the wallpaper and skipping niri's hotkey overlay; boot-phase timings priced the shell-side login handoff at 16 ms.

- **Displays are set over niri's IPC.** The settings' Displays page applies modes and transforms and persists only the delta into local.kdl (#26), and a failed apply persists nothing (#28).

- **Koguma grew out of a DnD spike into the desktop's file manager.** Tabs, the places sidebar (Home, Recent and Trash up top, then places and mounts), icon and details views, rubber-band select, sortable columns, an op queue with undo and a keyboard-first conflict dialog, rename, compress and extract, open-with over desktop entries, single instance, session restore, and the info rail docked right or bottom. Type-to-filter searches the subtree from a debounced background walk; thumbnails decode three at a time into an atlas that returns its tiles when entries evict.

- **Koguma browses the network.** gvfs and udisks2 mounts under Places, Connect to Server with a protocol picker whose pump relays gio's passwords and host-key questions, disconnect and eject from the right-click menu, and stale bookmarks that stay listed dimmed until a click reconnects them.

- **Quick Look became a reader.** Space peeks a file: text, csv and markdown read whole; epubs scroll as one continuous document with chapter typography and covers; pdfs page through; videos show a poster frame and duration; images zoom, pan and flip with the arrows. Rename opens with the name selected, so typing replaces it.

- **Koguma is the desktop's opener.** Images and PDFs open standalone from Enter or xdg-open, the arrows walk the containing directory's files of the same kind, and the video support grew teeth: libav decodes in-process (feature-gated on the sys crate, a named state when a codec is missing from the system's build), posters and a muted inline preview ride the listing, and the thumbnail pool gained a disk cache.

- **Higuma is the terminal.** alacritty_terminal behind an engine seam, the grid painted as one canvas element, vector box drawing, powerline and braille glyphs, tabs with kitty's jump chords, mouse reporting and selection, scrollback search with a regex toggle, DECSCUSR shapes and blink, a kitty-compatible config at the XDG path with the noctalia pastels built in, a prompt bar tapped from OSC 133/7 with a git segment, `KUMA_TERM=1` for dotfiles, the `-e` argv contract, and URL click-to-open.

- **Everything installs as a desktop app.** build.sh builds in the podman dev container (the host has no toolchain) and installs the shell, Koguma and Higuma with their menu entries, png app icons and the directory-handler binding; the desktop templates ship from the tree, one template, two substitutions.

- **Polkit prompts wear the lock screen's shape.** The shell registers as the polkit authentication agent (#65/#68): one centered card, exclusive keyboard, the identity resolved from unix-user and unix-group. The launcher honors OnlyShowIn/NotShowIn and Hidden with glib's exact semantics (#67), and the app icons paint full-color SVG through the renderer instead of alpha-masked silhouettes.

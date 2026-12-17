# Login screen setup

How kumaOS installs and starts `kuma-greeter`, kumaUI's login screen. It
also explains how to test the login screen without changing the one you
use.

## What to install

- `/usr/bin/kuma-greeter`: built from `kuma-shell/src/bin/kuma-greeter.rs`
  and built together with `kuma-shell`. Install both in `/usr/bin`, where
  SELinux labels them correctly (`bin_t`).
- `/usr/share/kumaos/greeter-niri.kdl`: the greeter compositor's niri
  config (`greeter-niri.kdl` in this repo). It has no keyboard shortcuts
  of its own, hides niri's list of shortcuts so that it cannot cover the
  login fields, and uses the same background color as the desktop.
- `/etc/greetd/config.toml`:

  ```toml
  [terminal]
  vt = 1

  [default_session]
  # if kuma-greeter fails, sign in on a text console (such as
  # Ctrl+Alt+F3) and switch to the tuigreet lines below
  command = "niri -c /usr/share/kumaos/greeter-niri.kdl -- /usr/bin/kuma-greeter"
  user = "greetd"
  # command = "tuigreet --time --remember --greeting 'Welcome to kumaOS' --cmd niri-session"
  # user = "greetd"
  ```

## How it works

greetd starts niri on VT1 as the `greetd` user, and niri starts
`kuma-greeter`. They pass along `GREETD_SOCK`, which the login screen uses
to talk to greetd. It uses the shell's default wallpaper and theme.

To sign in, type a username, then either:

- type a password and press Enter
- leave the password empty and press Enter to use a fingerprint, if there
  is a reader

The login screen shows PAM's messages under the password. If PAM asks for a
finger before it checks a typed password, the screen says so and waits
for the reader to finish. After sign-in, it closes and greetd starts the
desktop.

`kuma-greeter --version` prints its version and commit, like the other
apps, without opening the login screen. kumaOS can use it to check that it
has the right build.

## SELinux

The login screen runs as `xdm_t`, like greetd. Testing it from a user's
home directory caused two denials: one for fonts labeled `user_home_t`, and
one for fontconfig's cache. The fonts and wallpaper in kumaOS are system
files, so these should not happen there.

**Before releasing it, test it as the `greetd` user.** If fontconfig still
cannot write its cache, give the login screen its own cache directory:

```
# /usr/lib/tmpfiles.d/kuma-greeter.conf
d /var/cache/kuma-greeter 0700 greetd greetd -
```

Then set `XDG_CACHE_HOME=/var/cache/kuma-greeter` for `kuma-greeter`, for
example with `env` in greetd's command.

## If it fails

- If the login screen stops, greetd stops too. Add a drop-in for
  `greetd.service` with `Restart=on-failure` and `RestartSec=2`, so that it
  starts again. You can also sign in on a text console, if one is enabled.
- If its window cannot open, `kuma-greeter` writes the reason to its log
  and exits with an error.

## Test it safely

You can run a second greetd on VT2 without changing
`/etc/greetd/config.toml`. Keep your work saved, because signing in starts
a second desktop beside the one you are using.

1. Save this as `greetd-test.toml` somewhere of your own, with your user name and the path to your kumaUI checkout in place of the ones in capitals:

   ```toml
   [terminal]
   vt = 2

   [default_session]
   command = "niri -c /PATH/TO/kumaui/greeter-niri.kdl -- sh -c 'RUST_LOG=debug exec /var/usrlocal/bin/kuma-greeter 2>>/tmp/kuma-greeter.log'"
   user = "YOUR-USER"
   ```

   Never use `pkill greetd` to stop it, as that also stops the greetd for your own desktop.
2. Start the test:

   ```
   sudo systemd-run --unit=kuma-greeter-test greetd --config /path/to/your-copy.toml
   ```

3. Press Ctrl+Alt+F2 if the login screen does not appear, then sign in.
4. Press Ctrl+Alt+F1 to go back. The desktop may be on a different VT.
5. Stop the test:

   ```
   sudo systemctl stop kuma-greeter-test
   ```

Do not use `pkill greetd`, as it also stops the greetd for your own
desktop. This test shows that sign-in works, but running it as your own
user does not test the `greetd` user's SELinux setup.

The first test, on 2026-10-03, found these problems, which are now fixed:

- An ordinary window stopped with a Wayland error on niri, so the login
  screen uses layer-shell, like the bar.
- On a high-resolution screen, gpui could set a window's size to zero. niri
  closes the app when that happens. VENDORED.md describes the fix.
- niri's list of shortcuts covered the login fields, so it is now hidden.
- The login screen did not use the shell's wallpaper and theme.

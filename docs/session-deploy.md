# Session deployment

How kumaOS starts the desktop after sign-in. For the login screen, see
[greeter-deploy.md](greeter-deploy.md).

## Avoiding a black screen

After sign-in, these start one after another:

1. The login screen and its niri close.
2. greetd starts `niri-session`, which sets up the environment and starts
   `niri.service`.
3. When niri is ready, `graphical-session.target` starts.
4. `kuma-shell.service` starts after that target.

Until the shell draws the wallpaper, the screen shows only niri's
background, which is black by default. kumaUI cannot skip these steps, but
it can match that background to its own colors.

## What kumaUI provides

- `/usr/share/kumaos/session-niri.kdl` (from `session-niri.kdl` in
  this repo): the stock session config plus `layout.background-color`
  set to the shell's wallpaper base (`#11111B`) and
  `hotkey-overlay.skip-at-startup`. The gap between niri coming up
  and the shell painting the wallpaper is a solid color
  instead of a black flash.
- `greeter-niri.kdl`: the login screen's config, with the same background
  color, so it does not change during sign-in.

## What kumaOS sets up

A drop-in for `niri.service` that points the session compositor at
the shipped config:

```
# /etc/systemd/user/niri.service.d/kumaos.conf
[Service]
ExecStart=
ExecStart=/usr/bin/niri --session -c /usr/share/kumaos/session-niri.kdl
```

Nothing else needs to change. If the shell turns out to wait too long for
`graphical-session.target`, try `After=niri.service` in
`kuma-shell.service` instead. Keep using systemd to start it.

## Measuring it

To see what takes the time, sign in and run this. If your user ID is not
1000, change `user@1000.service` to match (`id -u` shows it):

```
journalctl -b -o short-precise \
  -u greetd.service -u user@1000.service \
  -u niri.service -u graphical-session.target \
  -u kuma-shell.service
```

Compare three parts:

- **greetd starting the session, to niri being ready.** If this is slow only
  the first time you sign in after a restart, starting the user's systemd
  earlier may help more than changing the order.
- **niri being ready, to `kuma-shell.service` starting.** This is the wait
  for `graphical-session.target`.
- **`kuma-shell.service` starting, to the bar opening.** The shell logs
  `boot: first bar up` at this point. To see it, set `RUST_LOG=info` for
  the service.

On the main test laptop, the bar opened 377 ms after the shell started
(2026-11-30, restarting the service). Don't use `boot: setup done` for
this. It is logged before any window opens, so it leaves out setting up the
GPU. That is why an older measurement of 16 ms was wrong.

The first sign-in after a restart has not been measured.

# Vendored gpui

kumaUI uses its own copy of [gpui](https://github.com/zed-industries/gpui), the UI framework from the Zed editor. It is in `vendor/gpui/`, which git ignores. The script below creates it from a fixed version of gpui and kumaUI's changes in `patches/`.

## Why not crates.io?

The gpui on crates.io has no session lock, which the lock screen needs, and none of the other changes listed below. Cargo can only replace a library with a changed copy, so using the crates.io version would still mean keeping our own.

## Download gpui

```
./scripts/vendor-gpui.sh            # the version kumaUI uses
./scripts/vendor-gpui.sh <commit>   # another version, to try it
```

kumaUI uses gpui 0.3.0, commit `531fd5df2f7fb9c6f8406f885c5254dfa5755ba9`. The script names the commit because a tag can be moved.

Run this before the first build, and again when the version or anything in
`patches/` changes. **It replaces `vendor/gpui`, so save any changes you made
there as patches first.** It stops if a patch no longer applies. kumaOS and
CI use the same script, so every build uses the same gpui.

## Change gpui

Every change needs both of these, in the same commit as the code that uses
it:

- a file in `patches/`
- an entry below

To move to a newer version of gpui:

1. Read gpui's `RELEASE_NOTES.md`, and run the script with the new commit.
2. Update any patches that no longer apply.
3. Change the commit here and in `scripts/vendor-gpui.sh`.
4. Check that the `[patch.crates-io]` list in `Cargo.toml` still matches the Linux ones that gpui's README recommends.

`vendor/gpui/AGENTS.md` is about contributing to gpui, not kumaUI.

## Local patches

- `crates/gpui/src/platform.rs`: a `name()` accessor on the
  `PlatformDisplay` trait (default `None`), implemented in
  `crates/gpui_platform_linux/src/linux/wayland/display.rs` to return the
  compositor's own wl_output name. The name was `pub(crate)` upstream,
  so the shell had no way to join a gpui display to the output names
  the session mirror (niri, sway) keys everything by; the per-output
  surfaces (#72) key their maps by that name.
- `crates/gpui/src/window.rs` and `crates/gpui/src/elements/div.rs`:
  `Window::focused_bounds()` says where the focused element was last
  laid out. Focus handles do not know where they are, so a scrolling
  list had no way to show the control that Tab moved to
  (`kuma-shell/src/keys.rs`).
- `crates/gpui/src/window.rs` and `crates/gpui/src/elements/div.rs`: `Window::tab_stop_bounds()` lists where each element that Tab can reach was last laid out, including in views reused from the last frame. gpui only knows the Tab order, so without it the arrow keys could not move to the control beside the focused one on screen (`kuma-shell/src/keys.rs`).
- `crates/gpui/src/app.rs`: a `kuma-debug: slab REMOVE window` info line
  in the window drop path (debugging aid; grep-able in the shell's log).
- `crates/gpui/src/app.rs`: `App::open_window_sync` is public. Since 0.3.0, `open_window` returns a task and opens the window on a later tick, for platforms that cannot open one at once. On Linux it then calls this same function. The shell needs each window as soon as it asks: `surfaces.rs` would otherwise find a bar missing and open a second one, and the lock screen covers the displays in order.
- `crates/gpui_platform_linux/src/linux/wayland/window.rs`: a `closed` flag on
  `WaylandWindowStatePtr`, set as the first act of `WaylandWindow::drop`.
  Clones of the pointer outlive the drop (the client's window map
  unregisters asynchronously, and the input dispatch retains the focused
  window's clone), so the compositor can deliver a `wl_pointer` leave
  (and enter) for a surface gpui has already removed, and forwarding it
  logged `window not found: WindowId(..)` twice per panel close (input +
  hover on the dead window). The forwarding methods (`handle_input`,
  `set_focused`, `set_hovered`, `report_visibility`, `set_appearance`,
  `set_button_layout`) now return early on a closed window.
- `crates/gpui_platform_linux/src/linux/wayland/client.rs`: outbound drag
  (`start_external_drag`) advertises `DndAction::Copy` only, where
  upstream advertises `Copy | Move`. Real targets (Nautilus) pick Move
  when given the choice, so a dragged file silently left its folder on
  drop; a file manager's outbound drags default to the non-destructive
  action. Found by the kuma-files DnD spike (issue #25).
- `crates/gpui_platform_linux/src/linux/wayland/client.rs`: `start_external_drag`
  attaches a drag icon surface where upstream passes `None`. With no
  icon, the compositor shows nothing while a drag is live (the ghost
  view renders inside the window only), so outbound drags look broken.
  The icon is a 128x32 Argb8888 rounded pill, CPU-rendered into a
  memfd-backed `wl_shm` pool, attached to a `wl_surface` created from
  the shared `wl_compositor`. The `DragIcon` object (file, pool,
  buffer, surface) rides on `ExternalDrag` and its `Drop` destroys all
  four when the drag finishes or cancels. The pill carries the file
  name (or an "N items" count), rasterized CPU-side with zed-font-kit's
  freetype loader, one A8 canvas per glyph; that adds `font-kit` (already in the build through gpui_renderer_wgpu, with its `source` feature) to `gpui_platform_linux`'s dependencies. Found by
  the kuma-files DnD spike (issue #25).
- `crates/gpui_platform_linux/src/linux/wayland/window.rs`: `set_size_and_scale`
  skips `wp_viewport::set_destination` when the size is zero. Layer
  surfaces start at zero size and get their real size from the layer
  configure, but a scale event can land first (niri announces
  `preferred_buffer_scale 2` before the configure on a 162-DPI panel),
  and `set_destination(0, 0)` is a viewporter protocol violation niri
  answers by killing the client. Found by the greeter rehearsal
  (docs/greeter-deploy.md); the lock screen never met it because the
  session niri is configured with scale 1.
- `crates/gpui/src/platform.rs`, `crates/gpui/src/app.rs`,
  `crates/gpui_platform_linux/src/linux/platform.rs`,
  `crates/gpui_platform_linux/src/linux/display_connection.rs` (X11 and headless refuse the lock), and the Wayland backend's
  `client.rs` and `window.rs`: the session lock (ext-session-lock-v1,
  ADR-0020). `App::lock_session()` returns a stream of
  `SessionLockEvent`, `App::unlock_session()` works only after `Locked`,
  and `WindowKind::SessionLock` is a display's lock surface. Breaking the
  protocol's rules is fatal, so the backend keeps them: it skips the
  first commit, keeps the configured size, refuses a second surface for
  an output, and closes a surface when its output's global goes. Upstream retires a removed output itself since 2026-12 (it used to keep reporting it), so the patch only adds the lock surface's close.
- `crates/gpui_renderer_wgpu/src/wgpu_context.rs` and
  `crates/gpui_renderer_wgpu/src/wgpu_renderer.rs`: a new GPU context tries
  Vulkan alone first, and keeps it only on a discrete or integrated GPU
  that passes the surface test. Upstream loads the OpenGL driver every
  time, to compare adapters it then passes over. On an AMD Radeon 660M
  (Mesa 26.2.7, sway in the test container), leaving it out opened the
  bar about 26 ms sooner and saved about 19 MB RSS and 12 MB PSS.
  Everything else (no Vulkan, one that cannot show the window, virtual
  and software GPUs, `ZED_DEVICE_ID`) falls back to upstream's full
  selection, OpenGL included, as does recovery from a lost device. The
  fallback was tested with no Vulkan driver, with one that cannot show
  the window, and with only software Vulkan: each chose what upstream
  chooses. Intel and NVIDIA hardware and a real device loss are untested.

- `crates/gpui_renderer_wgpu/src/cosmic_text_system.rs`: a color emoji face that swash cannot draw is removed from the font database. Upstream stopped removing letter-less faces (so CBDT emoji faces stay for fallback), but it now also counts COLR faces as color glyph faces. swash paints bitmap (CBDT/CBLC) emoji and cannot rasterize COLRv1, whose base outlines are empty, and Fedora's noto-emoji packaging switched to COLRv1 in April 2025. kumaOS vendors the CBDT NotoColorEmoji.ttf into its image (kuma repo, `assets/noto-emoji/`); this patch keeps a COLRv1 face of the same family from shadowing it and painting every emoji blank.
- `crates/gpui/src/elements/div.rs`: `debug_selector` records selectors in every build with `test-support`, as before Zed #65056, which limited it to debug builds. kumaUI's tests run with `--release`, and Koguma's and Kamuy's tests find elements by their selectors. Only the apps' dev-dependencies turn on `test-support`, so the apps themselves never pay for it.
- `crates/gpui_platform_linux/src/linux/wayland/window.rs`: `request_attention` asks for an xdg-activation token with no serial and passes it to `activate`. Upstream does nothing on Wayland. niri reads a token without a serial as a request for attention and marks the window urgent instead of focusing it. Higuma calls it when the bell rings in an unfocused window (#207).

## Good to know

These are not changes to gpui, but they affect how the apps are written.

- `WindowOptions.app_id` sets the Wayland app_id on the xdg_toplevel.
  kumaOS's dock matches windows to desktop entries by app_id, so a
  gpui app that omits it floats in the dock as an anonymous window
  (kuma-files sets `kuma-files`).
- The `svg()` element tints with the surrounding text color and
  discards the SVG's own colors (that is what makes theme-aware icons
  cheap). A multicolor icon must ship as a raster image: `img()` with
  a `RenderImage` renders true colors. Found by the Koguma app icon
  coming out white-on-green in the launcher and near-black in the
  dock.
- The Wayland CSD hook (`window_control_area` / the
  `on_hit_test_window_control` path) is a stub in this backend: a
  titlebar's close/maximize buttons must be self-drawn (kuma-files
  draws its own tab-strip close button and binds Ctrl+Q).
- `Window::resize` on a layer surface sends exactly the size it is given. Pass 0 for a side that stretches between two anchors, as the bar does for its width. Passing the current size would fix it there, and the surface would no longer follow its display.
- `open_window_sync` + `TitlebarOptions.title` is all a plain
  toplevel app needs; drag-out and drop-in ride the same
  `start_external_drag` / `FileDragPaths` plumbing the shell never
  touches.

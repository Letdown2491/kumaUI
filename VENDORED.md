# Vendored gpui

kumaUI uses its own copy of gpui, Zed's UI framework. It is in
`vendor/zed/`, which git ignores. The script below creates it from a fixed
version of Zed and kumaUI's changes in `patches/`.

## Why not crates.io?

The gpui on crates.io (0.2.2) does not support layer-shell, which the bar,
dock, and panels need. Zed's `main` branch does. Having our own copy also
lets us fix problems before Zed does.

## Download gpui

```
./scripts/vendor-gpui.sh            # the version kumaUI uses
./scripts/vendor-gpui.sh <commit>   # another version, to try it
```

kumaUI uses Zed commit `40180d9c40e2d20eb63d388bff920818f2910b53` (`main`,
2026-09-30).

Run this before the first build, and again when the version or anything in
`patches/` changes. **It replaces `vendor/zed`, so save any changes you made
there as patches first.** It stops if a patch no longer applies. kumaOS and
CI use the same script, so every build uses the same gpui.

## Change gpui

Every change needs both of these, in the same commit as the code that uses
it:

- a file in `patches/`
- an entry below

To move to a newer version of Zed:

1. Run the script with the new commit.
2. Update any patches that no longer apply.
3. Change the commit here and in `scripts/vendor-gpui.sh`.
4. Check that the `[patch.crates-io]` list in `Cargo.toml` still matches
   Zed's.

`vendor/zed/AGENTS.md` is about contributing to Zed, not kumaUI.

## Local patches

- `crates/gpui/src/platform.rs`: a `name()` accessor on the
  `PlatformDisplay` trait (default `None`), implemented in
  `crates/gpui_linux/src/linux/wayland/display.rs` to return the
  compositor's own wl_output name. The name was `pub(crate)` upstream,
  so the shell had no way to join a gpui display to the output names
  the session mirror (niri, sway) keys everything by; the per-output
  surfaces (#72) key their maps by that name.
- `crates/gpui/src/window.rs` and `crates/gpui/src/elements/div.rs`:
  `Window::focused_bounds()` says where the focused element was last
  laid out. Focus handles do not know where they are, so a scrolling
  list had no way to show the control that Tab moved to
  (`kuma-shell/src/keys.rs`).
- `crates/gpui/src/app.rs`: a `kuma-debug: slab REMOVE window` info line
  in the window drop path (debugging aid; grep-able in the shell's log).
- `crates/gpui_linux/src/linux/wayland/window.rs`: a `closed` flag on
  `WaylandWindowStatePtr`, set as the first act of `WaylandWindow::drop`.
  Clones of the pointer outlive the drop (the client's window map
  unregisters asynchronously, and the input dispatch retains the focused
  window's clone), so the compositor can deliver a `wl_pointer` leave
  (and enter) for a surface gpui has already removed, and forwarding it
  logged `window not found: WindowId(..)` twice per panel close (input +
  hover on the dead window). The forwarding methods (`handle_input`,
  `set_focused`, `set_hovered`, `report_visibility`, `set_appearance`,
  `set_button_layout`) now return early on a closed window.
- `crates/gpui_linux/src/linux/wayland/client.rs`: `GlobalRemove` retires
  the bound `wl_output` (registry names tracked in `output_global_names`).
  A compositor removes the global on unplug or output disable, the inert
  object sees no event of its own, and the upstream TODO left
  `cx.displays()` reporting outputs that are gone for the rest of the
  session. With ghosts, the shell's surfaces watch would keep creating
  layer surfaces the compositor immediately closes (a 2s create/close
  spin against a displayless compositor); retired outputs make
  `cx.displays()` truthful so the watch can idle.
- `crates/gpui_linux/src/linux/wayland/client.rs`: outbound drag
  (`start_external_drag`) advertises `DndAction::Copy` only, where
  upstream advertises `Copy | Move`. Real targets (Nautilus) pick Move
  when given the choice, so a dragged file silently left its folder on
  drop; a file manager's outbound drags default to the non-destructive
  action. Found by the kuma-files DnD spike (issue #25).
- `crates/gpui_linux/src/linux/wayland/client.rs`: `start_external_drag`
  attaches a drag icon surface where upstream passes `None`. With no
  icon, the compositor shows nothing while a drag is live (the ghost
  view renders inside the window only), so outbound drags look broken.
  The icon is a 128x32 Argb8888 rounded pill, CPU-rendered into a
  memfd-backed `wl_shm` pool, attached to a `wl_surface` created from
  the shared `wl_compositor`. The `DragIcon` object (file, pool,
  buffer, surface) rides on `ExternalDrag` and its `Drop` destroys all
  four when the drag finishes or cancels. The pill carries the file
  name (or an "N items" count), rasterized CPU-side with zed-font-kit's
  freetype loader, one A8 canvas per glyph; that adds two dependencies
  to `gpui_linux` (`font-kit`, already in the build via gpui_wgpu, and
  `pathfinder_geometry`, both from the vendored workspace). Found by
  the kuma-files DnD spike (issue #25).
- `crates/gpui_linux/src/linux/wayland/window.rs`: `set_size_and_scale`
  skips `wp_viewport::set_destination` when the size is zero. Layer
  surfaces start at zero size and get their real size from the layer
  configure, but a scale event can land first (niri announces
  `preferred_buffer_scale 2` before the configure on a 162-DPI panel),
  and `set_destination(0, 0)` is a viewporter protocol violation niri
  answers by killing the client. Found by the greeter rehearsal
  (docs/greeter-deploy.md); the lock screen never met it because the
  session niri is configured with scale 1.
- `crates/gpui_linux/src/linux/wayland/window.rs`: a layer surface's
  axis created at 0 stays at 0 in every later `set_size`, where upstream
  sends back the size from the last configure. Sending it back fixes
  the axis at that size, so a surface configured before another one
  claims its edge can never shrink: a side dock kept the screen's full
  height under the bar and ran past both ends of its space. Found by
  the crowded dock.
- `crates/gpui/src/platform.rs`, `crates/gpui/src/app.rs`,
  `crates/gpui_linux/src/linux/platform.rs`, and the Wayland backend's
  `client.rs` and `window.rs`: the session lock (ext-session-lock-v1,
  ADR-0020). `App::lock_session()` returns a stream of
  `SessionLockEvent`, `App::unlock_session()` works only after `Locked`,
  and `WindowKind::SessionLock` is a display's lock surface. Breaking the
  protocol's rules is fatal, so the backend keeps them: it skips the
  first commit, keeps the configured size, refuses a second surface for
  an output, and closes a surface when its output's global goes.
- `crates/gpui_wgpu/src/wgpu_context.rs` and
  `crates/gpui_wgpu/src/wgpu_renderer.rs`: a new GPU context tries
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

- `crates/gpui_wgpu/src/cosmic_text_system.rs`: color emoji faces are
  exempted from the "no 'm' in the charmap" face eviction. A color
  emoji font carries no letters, so eviction deleted Noto Color Emoji
  from the session's whole font database and every emoji character
  fell through to a notdef box in the terminal's primary mono face
  (found while drawing the kuma-term grid).
  Upstream gets away with it because Segoe Fluent Icons was the only
  letter-less face its test suite ever met. On formats: swash paints
  bitmap (CBDT/CBLC) emoji faces and cannot rasterize COLRv1, whose
  base outlines are empty. Fedora's noto-emoji packaging switched to
  COLRv1 in April 2025 and no longer packages a bitmap build, so
  kumaOS vendors the CBDT NotoColorEmoji.ttf into its image (kuma
  repo, `assets/noto-emoji/`); this patch is what lets that vendored
  face survive the eviction its letter-less charmap would otherwise
  trigger.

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
- `window.open_window` + `TitlebarOptions.title` is all a plain
  toplevel app needs; drag-out and drop-in ride the same
  `start_external_drag` / `FileDragPaths` plumbing the shell never
  touches.

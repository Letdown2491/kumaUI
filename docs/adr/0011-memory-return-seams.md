# ADR-0011: The Shell returns memory to the OS at two seams

Status: accepted (2026-10-03), amended 2026-11-29 (the arena cap, below)

## Context

The Shell is a weeks-long process on a laptop that suspends nightly.
glibc's per-thread arenas never shrink: every page a panel open, a toast,
or an icon decode ever touched stays mapped, and each suspend cycle swaps
the untouched ones out for good. Thirteen hours of a real session measured
619 MB swapped across ten 64 MB arena mappings, on a process whose working
set was a tenth of that. Separately, gpui's `img` element paints an image
into its window's atlas and never drops the tile; a notification's icon
that leaves the history would keep its atlas slot until the window dies.
A container probe (`scripts/memory-probe.sh`) confirmed both shapes:
growth plateaus (no unbounded leak), but the plateau sits far above the
working set, and icon-heavy notifications retain their decoded pixels and
atlas tiles past any use.

An allocator swap (mimalloc, as zed's own binary offers) was measured and
rejected: the plateau did not shrink and the startup baseline grew.

## Decision

Memory is returned at two seams, both inside kuma-shell, no vendor patch:

- **Icon death drops atlas tiles.** Wherever a notification leaves the
  history (dismiss, clear, cap eviction, id replacement with a different
  image), its raster icon's tiles are dropped via `App::drop_image`
  (`notifications.rs::drop_images`). The atlas page then empties and the
  next image reuses it instead of pushing a new one. `insert_notification`
  returns the entries the cap pushed out so the callers own the drop.
- **A 30 s background trim.** A detached task calls `malloc_trim(0)`,
  which walks every glibc arena and madvises the free pages away. It is
  cheap when there is nothing to release, and it uses the background
  executor's own timer, the same driver as the bar clock. This is the
  Shell's one deliberate force: glibc will not shrink an arena on
  request, so a recurring rake is the measured price of a working-set
  footprint.

## Consequences

- The Shell's steady footprint tracks its working set (history pixels
  stay: at most `MAX_HISTORY` icons), not its lifetime high-water.
- Dismissing a large notification batch can show a visible RSS drop
  within 30 s; that is the trim working, not a crash.
- The atlas page count is bounded by the concurrent image set, not the
  lifetime image set. Emoji and glyph tiles still live forever (a
  bounded, zed-level design choice; not touched).

## Amendment: the Shell caps its own arenas (2026-11-29)

The trim was not enough on its own. Under headless sway, five visits to
the settings' Backgrounds page (twenty 4K wallpapers) took the Shell's
private memory from about 90 MB to a 432 MB peak. 374 MB was still there
70 seconds after the panel closed, which is two trims later. With
`MALLOC_ARENA_MAX=2` the same build settled at 89 MB. What exactly holds
the pages in the uncapped arenas was not tracked down.

Commit b5a1b89 says the live service's override supplied the cap. That
setting is gone, and the memory probe went on exporting the variable for
itself, so it measured a Shell that session was not running. `main` now
calls `mallopt(M_ARENA_MAX, 2)` before any thread starts, and nothing
outside the binary has to set it. With no variable set, a build with
that call peaked at 219 MB and settled at 87 MB. A `MALLOC_ARENA_MAX` in
the environment still wins, to compare values. The probe leaves it unset
and visits the Backgrounds page.

Fewer arenas mean threads can wait on each other to allocate. That cost
has not been measured. The trim stays.

## Amendment: large blocks go straight back (2026-12-13)

With the arenas capped, the Shell still settled at one of three levels after the Wallpapers page: about 123, 147 or 170 MB. The steps are the size of one decoded 4K picture. glibc gives blocks over a threshold their own mapping, which goes back to the system when freed, but it raises that threshold (up to 32 MB) as such blocks are freed. Later pictures then come from the arenas, and the space stays at an arena's end, which `malloc_trim` does not reach outside the main arena. This probably also explains what held the pages in the uncapped arenas above.

`main` now sets the threshold to 2 MB, which stops it from moving, and the trim threshold to 4 MB. With the same values set from outside, five probe runs out of five settled between 120 and 125 MB. Each block over 2 MB now costs a mapping of its own, which is small beside decoding a picture. The cost on other work has not been measured.

The probe now repeats each load and fails if memory or open files keep growing. The limits are in `scripts/memory-probe-judge.py`.

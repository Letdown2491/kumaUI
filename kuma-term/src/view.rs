//! The gpui view: renders engine snapshots as one painted grid, feeds
//! keystrokes and scroll events back into the engine.
//!
//! The grid is a single custom element: run backgrounds and vector glyphs
//! paint as quads, text rows shape and paint directly. No per-row or
//! per-cell layout nodes, so a full-screen TUI costs the same handful of
//! quads a frame regardless of how many cells it touches.

use std::hash::Hasher;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui::{
    App, Bounds, ClipboardItem, Context, Div, FocusHandle, Focusable, FontStyle, FontWeight,
    KeyDownEvent, Keystroke, MouseButton, ParentElement, Pixels, Render, ScrollDelta, ScrollEvent,
    SharedString, Task, TextRun, UnderlineStyle, Window, WindowTextSystem, canvas, div, fill,
    point, prelude::*, px, size, underline_y_offset,
};
use log::warn;
use rustc_hash::FxHashMap;

use crate::encoder;
use crate::font;
use crate::glyphs;
use crate::palette::Rgb8;
use crate::term::{
    CellEdge, CursorShape, Engine, GridPoint, MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_MOTION_FLAG,
    MOUSE_NONE, MOUSE_RIGHT, MOUSE_WHEEL_DOWN, MOUSE_WHEEL_UP, MouseTracking, RenderCell, Row,
    SearchMatch, SelectMode, SelectSpan, UiEvent, Underline,
};
use crate::theme::Theme;

const PADDING: f32 = 8.0;

/// The cursor blink period, kitty's. Only a blinking DECSCUSR style
/// uses it; steady shapes never wake the paint.
const BLINK_PERIOD: Duration = Duration::from_millis(600);

/// How long the OSC 52 confirm card waits for an answer: past this it
/// denies itself and hands the keyboard back. The prompt only needs to
/// be patient while someone is looking at it.
const CLIPBOARD_ASK_TIMEOUT: Duration = Duration::from_secs(10);

/// Bound on the shaped-row cache: entries are small and a full clear on
/// overflow just costs one rebuild burst after very long scrolls.
const ROW_SHAPE_CACHE_CAP: usize = 4096;

/// Domain tag mixed into the row cache's keys.
const SHAPE_DOMAIN_ROW: u64 = 0x524f5730;

fn hsla_of(c: Rgb8) -> gpui::Hsla {
    let hex = ((c.0 as u32) << 16) | ((c.1 as u32) << 8) | c.2 as u32;
    gpui::rgb(hex).into()
}

/// How far the titlebar's backing sits above the grid's background,
/// as a pull toward the foreground. The family's number: Koguma's
/// sidebar and Kamuy's surface both sit about this far above their
/// window floors (the palette's panel_bg over its inset).
const BAR_LIFT: f32 = 0.04;

/// One step above the terminal background, pulled toward the
/// foreground: the titlebar's backing. Theme-relative on purpose, so
/// the lift follows whatever theme is pasted in (a dark theme bars
/// slightly lighter, a light theme slightly darker) on any desktop,
/// with or without the shell's wallpaper palette.
fn bar_background(background: Rgb8, foreground: Rgb8) -> Rgb8 {
    let mix = |b: u8, f: u8| (b as f32 + (f as f32 - b as f32) * BAR_LIFT).round() as u8;
    Rgb8(
        mix(background.0, foreground.0),
        mix(background.1, foreground.1),
        mix(background.2, foreground.2),
    )
}

/// Scrollback-search state, present only while the search bar is open.
/// Matches are buffer coordinates (the engine's own currency); the paint
/// pass projects them into viewport spans each frame, so scrolling and
/// new output keep the highlights glued to their text.
struct SearchState {
    query: String,
    /// the query reads as a regex (ctrl+enter toggles); literal text
    /// otherwise
    regex: bool,
    /// all matches, oldest history first
    matches: Vec<SearchMatch>,
    /// regex mode rejected the pattern outright; the bar says so
    bad_pattern: bool,
    /// which match enter / shift+enter cycles to
    current: usize,
    /// a rescan is in flight: the bar shows dots, the old highlights stay
    stale: bool,
}

/// The smooth-scroll animation, view-side: a fractional position in
/// lines back into history, gliding toward where the wheel wants it,
/// plus momentum for the touchpad (a fling's velocity carries past the
/// finger, decaying, and the position snaps to a row when the motion
/// dies, so the pointer mapping lands on real cells at rest).
///
/// The engine's grid stays integer: a tick decides which display
/// offset the engine sits at (the position's floor) and how far into
/// the next row the paint slides (its remainder). The partial row the
/// slide reveals at the screen's top edge comes from the engine's
/// `row_above`.
#[derive(Default)]
struct ScrollAnim {
    /// lines back into history, fractional
    pos: f32,
    /// where the wheel wants the position
    target: f32,
    /// lines per second: the touchpad fling's momentum
    vel: f32,
    /// when the last wheel event landed: momentum starts when the
    /// finger goes quiet
    last_input: Option<Instant>,
    /// when tick last ran
    last_tick: Option<Instant>,
    /// the position's remainder: how far into the next row the paint
    /// slides, read by the render between ticks
    frac: f32,
}

/// The glide's time constant: how fast pos approaches the target.
/// Short enough to track a finger, long enough to hide wheel stepping.
const GLIDE_T: f32 = 0.045;
/// Seconds of input quiet before momentum takes over from the finger.
const MOMENTUM_DELAY: f32 = 0.08;
/// The fling's decay time constant.
const MOMENTUM_TAU: f32 = 0.25;
/// Lines per second under which the motion counts as dead and the
/// position snaps to a row.
const MOMENTUM_MIN: f32 = 2.0;

impl ScrollAnim {
    /// A wheel notch: the target glides by `lines`, no momentum.
    fn wheel_lines(&mut self, lines: f32, history: usize, now: Instant) {
        self.target = (self.target + lines).clamp(0.0, history as f32);
        self.vel = 0.0;
        self.last_input = Some(now);
    }

    /// A touchpad pixel delta, in lines: direct manipulation (the
    /// target tracks the finger one to one, through the glide), and
    /// the velocity estimate the momentum rides.
    fn wheel_pixels(&mut self, lines: f32, history: usize, now: Instant) {
        if let Some(last) = self.last_input {
            let dt = now.duration_since(last).as_secs_f32();
            if dt > 0.001 {
                // smoothed over the recent events; clamped, so a
                // scheduler hiccup cannot fake a fling
                let inst = (lines / dt).clamp(-100.0, 100.0);
                self.vel = 0.6 * self.vel + 0.4 * inst;
            }
        }
        self.target = (self.target + lines).clamp(0.0, history as f32);
        self.last_input = Some(now);
    }

    /// One animation step: advance pos, apply momentum when the finger
    /// is quiet, snap to a row when the motion dies. Returns the
    /// engine offset and the paint fraction, plus whether the
    /// animation is still running.
    fn tick(&mut self, history: usize, now: Instant) -> (usize, f32, bool) {
        // the old instant, before this one took its place
        let last = self.last_tick.replace(now).unwrap_or(now);
        let dt = now.duration_since(last).as_secs_f32().min(0.1);
        let quiet = self
            .last_input
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(f32::INFINITY);
        if quiet > MOMENTUM_DELAY {
            if self.vel.abs() < MOMENTUM_MIN {
                // the motion dies: a real row to rest on
                self.vel = 0.0;
                self.target = self.target.round().clamp(0.0, history as f32);
            } else {
                self.target = (self.target + self.vel * dt).clamp(0.0, history as f32);
                self.vel *= (-dt / MOMENTUM_TAU).exp();
            }
        }
        // the glide toward the target
        self.pos += (self.target - self.pos) * (1.0 - (-dt / GLIDE_T).exp());
        self.pos = self.pos.clamp(0.0, history as f32);

        let base = self.pos.floor() as usize;
        self.frac = self.pos - base as f32;
        if (self.pos - self.target).abs() < 0.001 && self.vel.abs() < MOMENTUM_MIN {
            // settled: land exactly, and let the task stop
            self.pos = self.target;
            let base = self.pos.floor() as usize;
            self.frac = self.pos - base as f32;
            self.last_tick = None;
            return (base, self.frac, false);
        }
        (base, self.frac, true)
    }

    /// A programmatic jump (a prompt mark, a search hit) lands
    /// directly: the animation forgets its glide.
    fn reset(&mut self, offset: usize) {
        self.pos = offset as f32;
        self.target = offset as f32;
        self.vel = 0.0;
        self.frac = 0.0;
        self.last_input = None;
        self.last_tick = None;
    }
}

/// One terminal session: its own engine, PTY pump, and per-session UI
/// state. Everything the grid owns lives here; window-level state
/// (font, cell metrics, pointer gestures, blink) stays on the view.
struct Tab {
    /// stable session identity: pumps tag events with it, so a close
    /// reshuffling tab indexes cannot misroute an event onto the tab
    /// that slid into the old slot
    id: u64,
    engine: Engine,
    /// the shell's OSC 0/2 title, if it set one; the tab bar's label
    title: Option<String>,
    /// scrollback search; None means the bar is closed
    search: Option<SearchState>,
    /// the debounced rescan task; dropping it cancels the pending scan
    _search_task: Task<()>,
    /// bumped on every schedule, so a stale scan's late result is dropped
    search_generation: u64,
    /// this session's PTY reader; aborts if dropped
    _pump: Task<()>,
    /// The shell's reported working directory (OSC 7 / OSC 9;9,
    /// host-checked before it is kept): the next tab spawn inherits it
    /// if the directory still exists. `None` until the shell reported.
    cwd: Option<String>,
    /// The prompt marks (OSC 133;A), each the prompt line's depth below
    /// the history buffer's top: the coordinate that survives scrolling
    /// (the grid's own absolute lines shift on every scroll), converted
    /// to a display offset at jump time. Oldest first, capped; a resize
    /// reflows the grid and the marks drift with it, like every mark
    /// implementation's.
    marks: Vec<i64>,
    /// The program-status records (OSC 7501), one per report id (the
    /// root record's id is empty), with the protocol's own lifetimes:
    /// a new prompt ends the working and blocked ones, done and error
    /// survive until replaced or cleared. Capped, oldest dropped.
    status_records: Vec<StatusRecord>,
    /// The bell rang while this tab was in the background, and the tab
    /// has not been opened since (#207).
    bell: bool,
    /// The smooth-scroll animation: the fractional scroll position and
    /// its momentum, view-side only (the grid stays integer).
    scroll: ScrollAnim,
    /// Bumped when the animation task should start; a stale task's
    /// ticks stop at the bump, so two loops never run at once.
    scroll_generation: u64,
}

/// One program-status record on a tab. The report's message is parsed
/// by the tap and dropped here: the dot is this decoration's whole
/// vocabulary until a tooltip lands.
#[derive(Clone, Debug)]
struct StatusRecord {
    /// The report id; empty for the root record.
    id: String,
    state: term_tap::ProgramState,
}

/// The status-record cap: a program may report hierarchies of ids, and
/// a hostile one could report forever.
const STATUS_RECORDS_CAP: usize = 32;

/// The prompt-mark cap: a long session marks a prompt per command, and
/// the oldest marks are the least interesting to jump to.
const MARKS_CAP: usize = 1000;

/// Height of the tab bar, shown only while more than one tab is open.
const TAB_BAR_H: f32 = 22.0;

// the zoom chords' floor and ceiling, in points, the config's range
use crate::theme::{MAX_FONT_PT, MIN_FONT_PT};

pub struct TerminalView {
    /// one session per tab; at least one always exists
    tabs: Vec<Tab>,
    /// the focused tab
    active: usize,
    /// never reused, never reordered: the session ids the tab bar
    /// hands out (see `Tab::id`)
    next_tab_id: u64,
    theme: Theme,
    focus: FocusHandle,
    font: gpui::Font,
    cell_w: f32,
    cell_h: f32,
    /// The runtime font size in px: the zoom chords move this, not the
    /// theme's config value, so the next launch starts from the config
    /// again.
    font_size_px: f32,
    /// The context menu's anchor, window coordinates: a right-click
    /// opens it, an item click or any other press or key closes it.
    menu_at: Option<(f32, f32)>,
    /// The link under the right-click that opened the menu, if any: the
    /// menu then offers Open link and Copy link for it (#203).
    menu_link: Option<String>,
    /// niri was already asked to mark this window urgent since it was
    /// last focused, so later bells do not ask again (#207).
    attention_asked: bool,
    /// The title the window was last given, so it is set only when it
    /// changes.
    window_title: String,
    /// Where to show the "Ctrl+click to open" hint, window coordinates:
    /// set where the pointer first came over a link without Ctrl held,
    /// cleared when it leaves the link (#203).
    link_tip: Option<((f32, f32), String)>,
    cols: u16,
    lines: u16,
    /// a left-drag is actively stretching the selection
    selecting: bool,
    /// the cell the pointer is over, viewport coordinates: drives the URL
    /// hover underline and pointing-hand cursor
    hover: Option<(usize, usize)>,
    /// a pending OSC 52 clipboard write, shown as a confirm prompt
    /// instead of applied silently: any output that reaches the screen
    /// (a curl, a compromised ssh hop) could otherwise poison the
    /// clipboard while nobody watches. The id stamps which prompt a
    /// keystroke or a deny timer belongs to, so a stale timer can
    /// never slam a newer card shut.
    clipboard_ask: Option<ClipboardAsk>,
    /// A close waiting on the person because a program still runs (#204).
    close_ask: Option<CloseAsk>,
    /// the monotonic stamp source for `clipboard_ask`
    clipboard_ask_seq: u64,
    /// where the current left-press started, to tell a ctrl+click (open
    /// URL) from a drag (selection)
    down_cell: Option<(usize, usize, CellEdge)>,
    /// shaped rows keyed on the row's cell-content hash: a row the grid
    /// did not change skips the cell walk, the string build, and (through
    /// gpui's hash-keyed layout cache) the shaper itself. Content-keyed,
    /// so tabs share it soundly
    row_shapes: FxHashMap<u64, Arc<RowRender>>,
    /// Insertion order for `row_shapes`: eviction drops the oldest
    /// half instead of clearing wholesale, so a full-screen burst
    /// (cat a large file) cannot evict the prompt's own rows and
    /// force a full reshape every keystroke.
    shape_order: Vec<u64>,
    /// the blink phase for a blinking DECSCUSR style; typing forces it
    /// lit for one period, the blink task toggles it afterwards
    blink_visible: bool,
    /// when the last key reached the shell, so typing holds the cursor
    /// lit instead of blinking under it
    last_input: Instant,
    /// whether the last snapshot's cursor style asked for a blink
    cursor_blinking: bool,
    /// mirrored from the window each render; the blink task stays quiet
    /// while the window cannot see the cursor
    window_active: bool,
    /// What an input method is composing (#210): drawn at the cursor,
    /// or after the search bar's query, until it is typed.
    composing: Option<String>,
    /// The cursor's last cell, row and column: the input method's
    /// candidates open there, even while a program hides the cursor.
    ime_spot: (usize, usize),
    /// niri's own answer to "am I tiled": true while the IPC reports
    /// every window of this process inside the tiling layout. The
    /// xdg tiled states never carry it (on niri they are a CSD hint,
    /// and this client negotiates CSD), so the IPC is the only voice
    niri_tiled: bool,
    _palette_tick: Task<()>,
    _niri_tick: Task<()>,
    _blink: Task<()>,
}

impl TerminalView {
    /// `command` seeds the initial tab: `-e` from the argv, so a
    /// kuma-launch'd term runs the verb script instead of a shell.
    /// Tabs opened after that are plain shells.
    pub fn new(command: Option<Vec<String>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // niri closing the window (its close key, the overview) asks
        // first while a program runs, like the title bar's button
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |this, cx| this.window_may_close(window, cx))
                .unwrap_or(true)
        });
        let theme = Theme::load();
        // the window surface must opt into alpha before anything paints,
        // and subpixel AA is wrong over a translucent background
        if theme.background_opacity < 1.0 || theme.background_opacity_unfocused < 1.0 {
            window.set_background_appearance(gpui::WindowBackgroundAppearance::Transparent);
        }
        let family = font::pick_family(theme.font_family.as_deref(), window.text_system());
        let font = gpui::Font {
            family: family.into(),
            fallbacks: Some(theme.font_fallbacks()),
            ..Default::default()
        };
        let font_size = px(theme.font_size_px());
        let (cell_w, cell_h) = cell_metrics(&font, font_size, window.text_system());

        let focus = cx.focus_handle();
        window.focus(&focus, cx);

        // 80x24 until the first render fits the grid to the real viewport
        let window_size = alacritty_terminal::event::WindowSize {
            num_cols: 80,
            num_lines: 24,
            cell_width: cell_w as u16,
            cell_height: cell_h as u16,
        };
        let what = match &command {
            Some(argv) => argv[0].clone(),
            None => "the shell".to_string(),
        };
        let tab =
            Self::start_session(&theme, 1, window_size, cx, command, None).unwrap_or_else(|err| {
                // without a shell there is no terminal: say why and stop,
                // as `kuma-term -e` with a program that isn't there must
                eprintln!("kuma-term: cannot start {what}: {err}");
                std::process::exit(1)
            });

        // the wallpaper republishes the shell palette; swap the chrome
        // live so the terminal follows the session like kuma-files does
        let palette_tick = cx.spawn(async move |this, cx| {
            let mut beat = kuma_platform::palette::Beat::new();
            beat.changed();
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if !beat.changed() {
                    continue;
                }
                if this
                    .update_in(cx, |this, _window, cx| this.apply_shell_palette(cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        // the cursor blink: one task for the view's life. It advances
        // the phase and wakes the paint only while a blinking style is
        // live and the window can see it; typing resets the
        // phase through last_input, so the cursor holds lit under it
        let blink = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK_PERIOD).await;
                if this
                    .update(cx, |this, cx| {
                        if this.last_input.elapsed() < BLINK_PERIOD {
                            this.blink_visible = true;
                        } else {
                            this.blink_visible = !this.blink_visible;
                        }
                        if this.cursor_blinking && this.window_active {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });

        // the fold's niri half, on the palette's beat. niri's xdg
        // tiled states are a CSD hint (set for server-decorated
        // clients, and we negotiate CSD), never a tiling signal, so
        // the truth arrives over the IPC: every window of this pid
        // outside the floating set means the bar folds. No niri (any
        // other desktop) never answers, and the bar stays
        let niri_tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let own = cx
                    .background_spawn(async move { kuma_platform::niri::own_windows() })
                    .await;
                if let Ok(own) = own {
                    let tiled = own.iter().any(|w| w.is_floating == Some(false));
                    if this
                        .update(cx, |this, cx| {
                            if this.niri_tiled != tiled {
                                this.niri_tiled = tiled;
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        });

        // seed before the first paint: niri tiles a window at birth,
        // and the window is not in niri's list until it maps, so the
        // best pre-paint answer is "tiled while niri is there". A
        // window a rule floats at birth corrects within one tick
        let niri_tiled = kuma_platform::niri::own_windows().is_ok();

        Self {
            tabs: vec![tab],
            active: 0,
            next_tab_id: 2,
            theme,
            focus,
            font,
            cell_w,
            cell_h,
            font_size_px: font_size.as_f32(),
            menu_at: None,
            menu_link: None,
            attention_asked: false,
            window_title: String::new(),
            link_tip: None,
            cols: 80,
            lines: 24,
            selecting: false,
            hover: None,
            clipboard_ask: None,
            close_ask: None,
            clipboard_ask_seq: 0,
            down_cell: None,
            row_shapes: FxHashMap::default(),
            shape_order: Vec::new(),
            blink_visible: true,
            last_input: Instant::now(),
            cursor_blinking: false,
            window_active: false,
            composing: None,
            ime_spot: (0, 0),
            niri_tiled,
            _palette_tick: palette_tick,
            _niri_tick: niri_tick,
            _blink: blink,
        }
    }

    /// Spawn a session (engine + its PTY pump task) sized for the
    /// window; the caller places it in `tabs`. `id` is the session's
    /// stable identity: the pump tags every event with it. `cwd` seeds
    /// the child's working directory.
    fn start_session(
        theme: &Theme,
        id: u64,
        window_size: alacritty_terminal::event::WindowSize,
        cx: &mut Context<Self>,
        command: Option<Vec<String>>,
        cwd: Option<std::path::PathBuf>,
    ) -> std::io::Result<Tab> {
        let (tx, rx) = futures::channel::mpsc::unbounded::<UiEvent>();
        let engine = Engine::new(window_size, theme.clone(), tx, command, cwd)?;
        let pump = cx.spawn(async move |this, cx| {
            let mut rx = rx;
            'pump: while let Some(first) = rx.next().await {
                // drain everything already queued behind it and
                // coalesce: the pty's reader forwards one Wakeup per
                // 8 KiB read, so a fast burst (`cat` a large file,
                // `yes`) used to mean one UI dispatch and one repaint
                // request per chunk. One dispatch per batch, one
                // Wakeup in it; the snapshot lands after the drain, so
                // nothing is lost, only deferred into it. 64 events is
                // the batch ceiling: past it the rest waits for the
                // next pass and the UI thread still sees the pipe.
                let mut batch = Vec::with_capacity(4);
                batch.push(first);
                while batch.len() < 64 {
                    match rx.try_recv() {
                        Ok(event) => batch.push(event),
                        _ => break,
                    }
                }
                let mut events: Vec<UiEvent> = Vec::with_capacity(batch.len());
                let mut saw_wakeup = false;
                for event in batch {
                    match event {
                        UiEvent::Wakeup if saw_wakeup => {}
                        UiEvent::Wakeup => {
                            saw_wakeup = true;
                            events.push(UiEvent::Wakeup);
                        }
                        other => events.push(other),
                    }
                }
                for event in events {
                    if this
                        .update_in(cx, |this, window, cx| {
                            this.handle_event(id, event, window, cx)
                        })
                        .is_err()
                    {
                        break 'pump;
                    }
                }
            }
        });
        Ok(Tab {
            id,
            engine,
            title: None,
            search: None,
            _search_task: Task::ready(()),
            search_generation: 0,
            _pump: pump,
            cwd: None,
            marks: Vec::new(),
            status_records: Vec::new(),
            bell: false,
            scroll: ScrollAnim::default(),
            scroll_generation: 0,
        })
    }

    /// The focused session.
    fn active(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn active_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// Open a new session after the focused one, and focus it. Spawns
    /// in the active pane's reported directory (the shell integration's
    /// OSC 7) when it still exists, the process's cwd otherwise.
    fn spawn_tab(&mut self, cx: &mut Context<Self>) {
        let window_size = alacritty_terminal::event::WindowSize {
            num_cols: self.cols,
            num_lines: self.lines,
            cell_width: self.cell_w as u16,
            cell_height: self.cell_h as u16,
        };
        let cwd = existing_dir(self.active().cwd.as_deref());
        // a new tab is a fresh shell: `-e` seeds the initial tab only
        let id = self.next_tab_id;
        let tab = match Self::start_session(&self.theme, id, window_size, cx, None, cwd) {
            Ok(tab) => tab,
            Err(err) => {
                log::warn!("kuma-term: cannot spawn a tab: {err}");
                return;
            }
        };
        self.next_tab_id += 1;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        cx.notify();
    }

    /// Close a session; the last one closes the window (a terminal with
    /// no shell is nothing).
    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let id = self.tabs[index].id;
        if matches!(self.close_ask, Some(CloseAsk::Tab { id: asked, .. }) if asked == id) {
            self.close_ask = None;
        }
        if self.tabs.len() == 1 {
            window.remove_window();
            return;
        }
        let was_active = index == self.active;
        self.tabs.remove(index);
        if was_active {
            // the next tab slid into this index and takes focus; the
            // last tab falls back to its neighbor
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len() - 1;
            }
        } else if index < self.active {
            // keep pointing at the same tab, which shifted down
            self.active -= 1;
        }
        cx.notify();
    }

    /// Ctrl+Shift+N (#206): a new Higuma window, its own process like any
    /// other, starting in the folder a new tab would, else the home
    /// folder.
    fn open_window(&self) {
        let dir = new_window_dir(
            existing_dir(self.active().cwd.as_deref()),
            std::env::var_os("HOME").map(std::path::PathBuf::from),
        );
        // after an install replaced the binary, this process's own path
        // reads as deleted: the installed one on PATH stands in
        let exe = std::env::current_exe()
            .ok()
            .filter(|path| path.exists())
            .unwrap_or_else(|| "kuma-term".into());
        let mut command = std::process::Command::new(&exe);
        if let Some(dir) = &dir {
            command.current_dir(dir);
        }
        match command.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(err) => log::warn!(
                "kuma-term: cannot open a new window ({}): {err}",
                exe.display()
            ),
        }
    }

    /// Close a tab the person asked to close: first ask when a program
    /// still runs in it (#204). The shell exiting closes without this.
    fn request_close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        match tab.engine.foreground_program() {
            Some(program) => {
                // a tab other than the one in view is named, so the
                // question says which tab it means
                let name = (index != self.active)
                    .then(|| tab.title.clone().unwrap_or_else(|| "shell".to_string()));
                self.close_ask = Some(CloseAsk::Tab {
                    id: tab.id,
                    program,
                    name,
                });
                cx.notify();
            }
            None => self.close_tab(index, window, cx),
        }
    }

    /// The programs running in front of each tab's shell.
    fn running_programs(&self) -> Vec<String> {
        self.tabs
            .iter()
            .filter_map(|tab| tab.engine.foreground_program())
            .collect()
    }

    /// Whether the window may close now; if a program runs, ask instead.
    fn window_may_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        let programs = self.running_programs();
        if programs.is_empty() {
            return true;
        }
        self.close_ask = Some(CloseAsk::Window {
            programs,
            tabs: self.tabs.len(),
        });
        cx.notify();
        false
    }

    /// The title bar's close button: the same question as niri's close.
    fn request_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_may_close(window, cx) {
            window.remove_window();
        }
    }

    /// The person's answer to a pending close.
    fn answer_close(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = self.close_ask.take() else {
            return;
        };
        cx.notify();
        if !close {
            return;
        }
        match ask {
            CloseAsk::Tab { id, .. } => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    self.close_tab(index, window, cx);
                }
            }
            CloseAsk::Window { .. } => window.remove_window(),
        }
    }

    /// Focus a tab by index; a stale search resyncs on the way in.
    fn switch_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() || index == self.active {
            return;
        }
        self.active = index;
        self.tabs[index].bell = false;
        // a mid-drag tab switch must not stretch the new tab's
        // selection; the old tab keeps its own
        self.selecting = false;
        self.down_cell = None;
        self.hover = None;
        self.link_tip = None;
        // a search left stale by background output resyncs on the way in
        let needs_rescan = self.tabs[index]
            .search
            .as_ref()
            .is_some_and(|search| !search.query.is_empty() && search.stale);
        if needs_rescan {
            self.schedule_search(false, cx);
        }
        cx.notify();
    }

    /// Step the focused tab by delta (wrapping).
    fn cycle_tab(&mut self, delta: i32, cx: &mut Context<Self>) {
        let count = self.tabs.len() as i32;
        let next = ((self.active as i32 + delta).rem_euclid(count)) as usize;
        self.switch_tab(next, cx);
    }

    /// Focus the nth tab (0-based); out of range is a no-op.
    fn jump_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.switch_tab(index, cx);
    }

    /// Jump to the previous (delta -1) or next (delta 1) prompt mark
    /// (OSC 133;A), scrolling it to the viewport's top: kitty's
    /// scroll_to_prompt. A mark's depth converts to a display offset
    /// against the history size at jump time, since both the history
    /// and the mark's coordinate move together as output scrolls.
    fn jump_prompt(&mut self, delta: i32, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let tab = self.active();
        let history = tab.engine.history_size() as i64;
        // the viewport's top row's depth: history minus how far the
        // viewport is scrolled into it
        let top_depth = history - tab.engine.display_offset() as i64;
        let target = if delta < 0 {
            tab.marks
                .iter()
                .rev()
                .find(|&&depth| depth < top_depth)
                .copied()
        } else {
            tab.marks.iter().find(|&&depth| depth > top_depth).copied()
        };
        let Some(depth) = target else { return };
        // depth q sits at the viewport's top when the display offset is
        // history - q; a mark on the live screen (q above the history
        // line) clamps to 0, the live viewport
        let offset = (history - depth).max(0) as usize;
        self.active_mut().scroll.reset(offset);
        self.active().engine.scroll_to_offset(offset);
        cx.notify();
    }

    fn handle_event(
        &mut self,
        id: u64,
        event: UiEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A session's pump outlives its tab whenever an orphaned
        // process holds the pty open: events keep arriving after
        // close_tab, and surviving tabs shift indexes on every close.
        // Route by the session id, not the index, so a stale event is
        // dropped (tab gone) or lands on the tab that actually owns
        // the session; indexing by a stale index both panicked
        // (self.tabs[tab] on a removed tab) and answered one tab's
        // query replies into another tab's pty.
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        match event {
            UiEvent::Wakeup => {
                // a background tab's output waits for its turn: the
                // snapshot picks the grid up whenever it is focused
                if index != self.active {
                    return;
                }
                // while the search bar is open, output shifts the buffer:
                // rescan (debounced) so the count and highlights follow
                let needs_rescan = self.tabs[index]
                    .search
                    .as_ref()
                    .is_some_and(|search| !search.query.is_empty() && !search.stale);
                if needs_rescan {
                    if let Some(search) = self.tabs[index].search.as_mut() {
                        search.stale = true;
                    }
                    self.schedule_search(false, cx);
                }
                cx.notify();
            }
            UiEvent::Title(title) => {
                // cleaned once, here: every place the title shows
                // reads this
                self.tabs[index].title = Some(clean_title(&title));
                cx.notify();
            }
            UiEvent::ResetTitle => {
                self.tabs[index].title = None;
                cx.notify();
            }
            UiEvent::Bell => {
                let ring = bell_ring(
                    index == self.active,
                    window.is_window_active(),
                    self.attention_asked,
                );
                if ring.mark_tab && !self.tabs[index].bell {
                    self.tabs[index].bell = true;
                    cx.notify();
                }
                if ring.ask_attention {
                    self.attention_asked = true;
                    window.request_attention();
                }
            }
            UiEvent::Exit => {
                // one session's shell exiting closes that tab; the last
                // one closes the window
                self.close_tab(index, window, cx);
            }
            UiEvent::ColorRequest(index_, format) => {
                let color = self.tabs[index].engine.resolve_index(index_);
                self.tabs[index].engine.input(format(color));
            }
            UiEvent::TextAreaSizeRequest(format) => {
                let size = self.tabs[index].engine.window_size();
                self.tabs[index].engine.input(format(size));
            }
            UiEvent::ClipboardStore(text) => {
                // kitty's ask: the write waits for a keystroke at the
                // prompt, and the prompt denies itself after ten
                // seconds, so a card nobody is looking at can never
                // hold the keyboard hostage. The stamp is what keeps a
                // spent timer from denying a newer prompt. While a
                // prompt is up, further stores are ignored: a flood
                // re-sending just under the timeout would re-arm the
                // timer forever and hold the keyboard indefinitely, so
                // one deny window bounds every flood.
                if self.clipboard_ask.is_some() {
                    log::info!("osc 52 clipboard write: a prompt is already up, store ignored");
                    return;
                }
                self.clipboard_ask_seq += 1;
                let ask_id = self.clipboard_ask_seq;
                let from = self.tabs[index]
                    .title
                    .clone()
                    .unwrap_or_else(|| "shell".to_string());
                self.clipboard_ask = Some(ClipboardAsk {
                    id: ask_id,
                    text,
                    from,
                    since: std::time::Instant::now(),
                });
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(CLIPBOARD_ASK_TIMEOUT).await;
                    let _ = this.update(cx, |this, cx| {
                        if this
                            .clipboard_ask
                            .as_ref()
                            .is_some_and(|ask| ask.id == ask_id)
                        {
                            this.clipboard_ask = None;
                            log::info!("osc 52 clipboard write: denied by timeout");
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            UiEvent::PromptMark(depth) => {
                let tab = &mut self.tabs[index];
                if tab.marks.len() == MARKS_CAP {
                    tab.marks.remove(0);
                }
                tab.marks.push(depth);
                // the protocol's lifetime rule: a new prompt ends every
                // working and blocked record (the command ran, the
                // wait is over); done and error survive, the result
                // stays visible until the next run
                prompt_ends_records(&mut tab.status_records);
            }
            UiEvent::CommandFinished(code) => {
                // the honest command-finish event; the program-status
                // and notification landings compose with it
                log::debug!("command finished: {code:?}");
            }
            UiEvent::Cwd { host, path } => {
                if cwd_report_is_local(host.as_deref()) {
                    self.tabs[index].cwd = Some(path);
                } else {
                    log::info!("ignoring a cwd report from another host: {host:?}");
                }
            }
            UiEvent::ProgramStatus(status) => {
                apply_status(&mut self.tabs[index].status_records, &status);
                if index == self.active {
                    cx.notify();
                }
            }
            UiEvent::PtyWrite(bytes) => self.tabs[index].engine.input(bytes),
        }
    }

    /// A republished shell palette: swap the chrome colors in place, no
    /// restart. The tick only calls this when the file changed.
    fn apply_shell_palette(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = Theme::shell_palette_text() {
            crate::theme::apply_shell_palette(&mut self.theme, &text);
            for tab in &mut self.tabs {
                tab.engine.set_theme(self.theme.clone());
            }
            cx.notify();
        }
    }

    /// The render for one grid row: cache hit returns the stored build,
    /// miss builds and stores, so an unchanged row skips the cell walk.
    /// gpui's line-layout cache, keyed by the text and its runs, spares
    /// the shaper.
    fn row_render(&mut self, row: &Row) -> Arc<RowRender> {
        let key = SHAPE_DOMAIN_ROW ^ hash_row(row);
        if let Some(cached) = self.row_shapes.get(&key) {
            return cached.clone();
        }
        let built = Arc::new(build_row(row, &self.font, &self.theme));
        if self.row_shapes.len() >= ROW_SHAPE_CACHE_CAP {
            // drop the oldest half by insertion order: a wholesale
            // clear let one scrolling burst wipe the idle screen's
            // rows and reshape them all on the next paint
            let evict = self.row_shapes.len() / 2;
            for key in self.shape_order.drain(..evict) {
                self.row_shapes.remove(&key);
            }
        }
        self.row_shapes.insert(key, built.clone());
        self.shape_order.push(key);
        built
    }

    /// Paste from the clipboard, bracketed when the shell asked for it.
    fn paste(&mut self, cx: &mut Context<Self>) {
        if self.asking() {
            return;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        let Some(text) = item.text() else { return };
        self.paste_text(&text);
    }

    /// The middle-click road: the primary selection pastes (the X11
    /// habit), stripped of its bracketed markers like any paste. An
    /// empty primary is a no-op, not an error.
    fn paste_primary(&mut self, cx: &mut Context<Self>) {
        if self.asking() {
            return;
        }
        let Some(item) = cx.read_from_primary() else {
            return;
        };
        let Some(text) = item.text() else { return };
        self.paste_text(&text);
    }

    /// Whether a question (close, or the clipboard) waits for its answer:
    /// every kind of input waits with it, pastes and drops included.
    fn asking(&self) -> bool {
        self.close_ask.is_some() || self.clipboard_ask.is_some()
    }

    /// One paste, however it arrived: bracketed when the shell asked,
    /// newlines normalized to carriage returns, markers stripped.
    fn paste_text(&mut self, text: &str) {
        let mut bytes = Vec::with_capacity(text.len() + 16);
        if self.active().engine.bracketed_paste() {
            bytes.extend_from_slice(b"\x1b[200~");
            bytes.extend_from_slice(&paste_payload(text));
            bytes.extend_from_slice(b"\x1b[201~");
        } else {
            bytes.extend_from_slice(&paste_payload(text));
        }
        self.active().engine.input(bytes);
    }

    /// Files dropped on the window (#205): their paths, quoted for the
    /// shell, typed like a paste and never run.
    fn drop_paths(
        &mut self,
        paths: &[std::path::PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // a pending question owns the keyboard, and a drop is input
        if self.asking() {
            return;
        }
        if let Some(text) = dropped_paths_text(paths) {
            self.paste_text(&text);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Open the search bar, prefilled from the selection when it is a
    /// single line; closing clears the highlights. No grid row is
    /// reserved either way: the bar floats over the bottom row.
    fn toggle_search(&mut self, cx: &mut Context<Self>) {
        if self.active_mut().search.take().is_some() {
            cx.notify();
            return;
        }
        let query = self
            .active()
            .engine
            .selection_text()
            .filter(|text| text.len() <= 200 && !text.contains(['\n', '\r']))
            .unwrap_or_default();
        self.active_mut().search = Some(SearchState {
            query,
            regex: false,
            matches: Vec::new(),
            bad_pattern: false,
            current: 0,
            stale: false,
        });
        self.schedule_search(true, cx);
        cx.notify();
    }

    /// Rescan the buffer for the current query: debounced, generation
    /// guarded, scan on the background executor through the engine's
    /// search handle (the term lock is fair, so the pump and renderer
    /// interleave with the scan).
    fn schedule_search(&mut self, fresh: bool, cx: &mut Context<Self>) {
        let tab = self.active;
        self.tabs[tab].search_generation += 1;
        let generation = self.tabs[tab].search_generation;
        let Some(search) = self.tabs[tab].search.as_ref() else {
            return;
        };
        if search.query.is_empty() {
            cx.notify();
            return;
        }
        let query = search.query.clone();
        let regex = search.regex;
        let handle = self.tabs[tab].engine.search_handle();
        self.tabs[tab]._search_task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let scan = cx
                .background_executor()
                .spawn(async move { handle.search(&query, regex) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.tabs[tab].search_generation != generation {
                    return; // a newer scan owns the result
                }
                let Some(search) = this.tabs[tab].search.as_mut() else {
                    return;
                };
                // a rescan keeps the cycled match when it still exists
                // (new output shifts buffer lines); a fresh query starts
                // at the oldest match
                let was_empty = search.matches.is_empty();
                let keep = search.matches.get(search.current).copied();
                let keep_index = search.current;
                search.matches = scan.matches;
                search.bad_pattern = scan.bad_pattern;
                search.stale = false;
                search.current = if was_empty {
                    0
                } else {
                    keep.and_then(|hit| search.matches.iter().position(|m| *m == hit))
                        .unwrap_or_else(|| keep_index.min(search.matches.len().saturating_sub(1)))
                };
                // a fresh query reveals the oldest match when it is
                // off-screen, so typing jumps straight to the first hit
                let jump = fresh.then(|| search.matches.first().copied()).flatten();
                if let Some(hit) = jump {
                    this.reveal_match(tab, hit);
                }
                cx.notify();
            });
        });
    }

    /// The query changed: drop the stale highlights and rescan.
    fn query_edited(&mut self, cx: &mut Context<Self>) {
        let Some(search) = self.active_mut().search.as_mut() else {
            return;
        };
        search.matches.clear();
        search.current = 0;
        if search.query.is_empty() {
            search.stale = false;
            self.active_mut().search_generation += 1; // any in-flight scan is moot
            cx.notify();
            return;
        }
        // an edit invalidates the old scan's verdicts, bad pattern
        // included; the rescan produces the fresh ones
        search.stale = true;
        search.bad_pattern = false;
        self.schedule_search(true, cx);
    }

    /// Keys while the search bar is open: the query gets the typing,
    /// enter and the arrows cycle, esc closes, and nothing reaches the
    /// shell until the bar is gone. Always consumes.
    fn search_key(&mut self, k: &Keystroke, cx: &mut Context<Self>) {
        let edit = match k.key.as_str() {
            "escape" => {
                self.active_mut().search = None;
                cx.notify();
                return;
            }
            "enter" if k.modifiers.shift => {
                self.cycle_search(-1);
                cx.notify();
                return;
            }
            // ctrl+enter flips the query's reading: literal text or a
            // regex, kitty's convention. A stale pattern never lingers:
            // the flip rescans
            "enter" if k.modifiers.control => {
                let Some(search) = self.active_mut().search.as_mut() else {
                    return;
                };
                search.regex = !search.regex;
                true
            }
            "enter" | "down" => {
                self.cycle_search(1);
                cx.notify();
                return;
            }
            "up" => {
                self.cycle_search(-1);
                cx.notify();
                return;
            }
            "backspace" => {
                let Some(search) = self.active_mut().search.as_mut() else {
                    return;
                };
                search.query.pop();
                true
            }
            // ctrl+u clears the line, shell habit
            "u" if k.modifiers.control => {
                let Some(search) = self.active_mut().search.as_mut() else {
                    return;
                };
                search.query.clear();
                true
            }
            _ => {
                let printable = !k.modifiers.control
                    && !k.modifiers.alt
                    && !k.modifiers.platform
                    && k.key_char.is_some();
                if printable {
                    let Some(search) = self.active_mut().search.as_mut() else {
                        return;
                    };
                    search
                        .query
                        .push_str(k.key_char.as_deref().unwrap_or_default());
                    true
                } else {
                    // swallowed: the shell must not see stray chords
                    // while the bar is open
                    false
                }
            }
        };
        if edit {
            self.query_edited(cx);
        }
    }

    /// Step the current match by `delta` (-1 or 1, wrapping) and reveal it.
    fn cycle_search(&mut self, delta: i32) {
        let Some(search) = self.active_mut().search.as_mut() else {
            return;
        };
        if search.matches.is_empty() {
            return;
        }
        let count = search.matches.len() as i32;
        search.current = ((search.current as i32 + delta).rem_euclid(count)) as usize;
        let hit = search.matches[search.current];
        let tab = self.active;
        self.reveal_match(tab, hit);
    }

    /// Scroll the viewport so a match's first row is visible, with the
    /// minimal movement: a match above the viewport lands on the top
    /// row, one below on the last row. No-op when already visible.
    fn reveal_match(&mut self, tab: usize, hit: SearchMatch) {
        let lines = self.lines as i32;
        let offset = self.tabs[tab].engine.display_offset() as i32;
        let top = hit.from.line + offset;
        let target = if top < 0 {
            -hit.from.line
        } else if top >= lines {
            lines - 1 - hit.from.line
        } else {
            return;
        };
        self.tabs[tab].scroll.reset(target.max(0) as usize);
        self.tabs[tab]
            .engine
            .scroll_to_offset(target.max(0) as usize);
    }

    /// Move the runtime font size: re-measure the cell grid and let
    /// the render's fit pass resize the PTY (SIGWINCH), the same way a
    /// window resize reflows it. The theme's config value never moves,
    /// so the next launch starts from the config again.
    fn set_font_size(&mut self, pt: f32, window: &mut Window, cx: &mut Context<Self>) {
        let size = px(pt * 96.0 / 72.0);
        if size.as_f32() == self.font_size_px {
            return;
        }
        self.font_size_px = size.as_f32();
        let (cell_w, cell_h) = cell_metrics(&self.font, size, window.text_system());
        self.cell_w = cell_w;
        self.cell_h = cell_h;
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k: &Keystroke = &event.keystroke;
        // the raw names, for chord debugging: RUST_LOG=debug names
        // exactly what the platform handed the view
        log::debug!("key: {:?} modifiers {:?}", k.key, k.modifiers);
        // every key ends here: past the view, gpui would type it again
        // through the input method's handler (#210)
        cx.stop_propagation();

        // a pending close eats the keyboard until answered: Enter or y
        // closes, Escape or n keeps it open, anything else is swallowed
        if self.close_ask.is_some() {
            match k.key.as_str() {
                "enter" | "y" => self.answer_close(true, window, cx),
                "escape" | "n" => self.answer_close(false, window, cx),
                _ => {}
            }
            cx.stop_propagation();
            return;
        }

        // the OSC 52 prompt eats the keyboard until answered: y allows,
        // n or escape denies, everything else is swallowed, not
        // forwarded, so the shell never reacts to a keystroke the user
        // made while looking at the security question
        if self.clipboard_ask.is_some() {
            // a bare y, and not in the first moment: a program can print
            // "Continue? [y/N]" as it asks, and the y meant for that
            // must not approve a card nobody has read yet
            let bare = !(k.modifiers.control || k.modifiers.alt || k.modifiers.platform);
            let read = self
                .clipboard_ask
                .as_ref()
                .is_some_and(|ask| ask.since.elapsed() >= CLIPBOARD_ASK_SETTLE);
            match k.key.as_str() {
                "y" if bare && read => {
                    if let Some(ask) = self.clipboard_ask.take() {
                        cx.write_to_clipboard(ClipboardItem::new_string(ask.text));
                    }
                    cx.notify();
                }
                "n" | "escape" => {
                    self.clipboard_ask = None;
                    cx.notify();
                }
                _ => {}
            }
            cx.stop_propagation();
            return;
        }

        // tab management, kitty's chords: the shell never sees these
        if k.modifiers.control && k.modifiers.shift {
            match k.key.as_str() {
                "t" => {
                    self.spawn_tab(cx);
                    cx.stop_propagation();
                    return;
                }
                "n" => {
                    self.open_window();
                    cx.stop_propagation();
                    return;
                }
                "w" => {
                    let tab = self.active;
                    self.request_close_tab(tab, window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        // jump to a tab: ctrl+shift+1..9, kitty's goto_tab. The wayland
        // key path clears the shift flag from single-char symbol keys
        // (shift+1 arrives as "!", shift=false), so a glyph under
        // control implies shift was held; the digit names keep the
        // flag requirement, or plain ctrl+1..9 would stop reaching the
        // shell
        if k.modifiers.control {
            let index = match k.key.as_str() {
                "!" => Some(0),
                "@" => Some(1),
                "#" => Some(2),
                "$" => Some(3),
                "%" => Some(4),
                "^" => Some(5),
                "&" => Some(6),
                "*" => Some(7),
                "(" => Some(8),
                "1" if k.modifiers.shift => Some(0),
                "2" if k.modifiers.shift => Some(1),
                "3" if k.modifiers.shift => Some(2),
                "4" if k.modifiers.shift => Some(3),
                "5" if k.modifiers.shift => Some(4),
                "6" if k.modifiers.shift => Some(5),
                "7" if k.modifiers.shift => Some(6),
                "8" if k.modifiers.shift => Some(7),
                "9" if k.modifiers.shift => Some(8),
                _ => None,
            };
            if let Some(index) = index {
                self.jump_tab(index, cx);
                return;
            }
        }
        // ctrl+tab / ctrl+shift+tab cycle, kitty's convention
        if k.modifiers.control && k.key == "tab" {
            self.cycle_tab(if k.modifiers.shift { -1 } else { 1 }, cx);
            cx.stop_propagation();
            return;
        }

        // clipboard chords first; the shell never sees these
        if k.modifiers.control && k.modifiers.shift {
            match k.key.as_str() {
                "c" => {
                    if let Some(text) = self.active().engine.selection_text() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    cx.stop_propagation();
                    self.paste(cx);
                    return;
                }
                // scrollback search, kitty's binding
                "f" => {
                    self.toggle_search(cx);
                    cx.stop_propagation();
                    return;
                }
                // prompt-mark jumps, kitty's scroll_to_prompt chords:
                // previous/next prompt (the shell integration's OSC
                // 133;A marks)
                "z" => {
                    self.jump_prompt(-1, cx);
                    return;
                }
                "x" => {
                    self.jump_prompt(1, cx);
                    return;
                }
                _ => {}
            }
        }

        // an open context menu eats the keyboard: any key closes it and
        // is consumed, so the shell never sees the keystroke a user
        // made while dismissing the menu
        if self.menu_at.take().is_some() {
            cx.notify();
            cx.stop_propagation();
            return;
        }

        // font zoom, every terminal's chords: = / - step a point, 0
        // resets to the config's size. The render's fit pass turns the
        // new cell metrics into a PTY resize (SIGWINCH), so the
        // program reflows the same way a window resize reflows it.
        // Shift rides along: the wayland key path clears the shift
        // flag from symbol keys, so + arrives as its glyph
        if k.modifiers.control {
            let step = match k.key.as_str() {
                // the numpad's kp_ prefix is stripped by the key path,
                // so the keypad plus arrives as "add"
                "=" | "+" | "plus" | "add" | "numpad_add" => Some(1.0),
                "-" | "minus" | "subtract" | "numpad_subtract" => Some(-1.0),
                "0" => Some(0.0),
                _ => None,
            };
            if let Some(step) = step {
                let pt = if step == 0.0 {
                    self.theme.font_size_pt
                } else {
                    (self.font_size_px * 72.0 / 96.0 + step).clamp(MIN_FONT_PT, MAX_FONT_PT)
                };
                self.set_font_size(pt, window, cx);
                cx.stop_propagation();
                return;
            }
        }

        // while the search bar is open it eats the keyboard: typing goes
        // to the query, not to the shell
        if self.active().search.is_some() {
            self.search_key(k, cx);
            cx.stop_propagation();
            return;
        }

        let app_cursor = self.active().engine.app_cursor();
        if let Some(bytes) = encoder::encode(k, app_cursor, self.active().engine.kitty_flags()) {
            // landing input collapses any active selection, like every
            // terminal; bare modifier presses do not
            self.active_mut().engine.clear_selection();
            // typing holds the cursor lit through the next blink period
            self.blink_visible = true;
            self.last_input = Instant::now();
            cx.stop_propagation();
            self.active().engine.input(bytes);
        }
    }

    /// The grid cell a window-coordinate pointer sits over, plus which half
    /// of the cell: both anchor the selection ends.
    fn cell_at(&self, x: f32, y: f32) -> (usize, usize, CellEdge) {
        let col = (((x - PADDING) / self.cell_w).floor().max(0.0) as usize)
            .min(self.cols.max(1) as usize - 1);
        let row = (((y - PADDING) / self.cell_h).floor().max(0.0) as usize)
            .min(self.lines.max(1) as usize - 1);
        let into_cell = (x - PADDING) - col as f32 * self.cell_w;
        let edge = if into_cell < self.cell_w / 2.0 {
            CellEdge::Left
        } else {
            CellEdge::Right
        };
        (row, col, edge)
    }

    /// The URL under a viewport cell, if any: an OSC 8 span first (the
    /// program's own link), else the text-detected span. Bare www.
    /// hosts get the scheme.
    fn url_at(&self, row: usize, col: usize) -> Option<String> {
        // one row of cells, not a whole-grid snapshot: this runs per
        // mouse move while a link is hovered
        let row_cells = self.active().engine.row_cells(row)?;
        if let Some(link) = row_cells
            .links
            .iter()
            .find(|span| col >= span.start && col < span.start + span.len)
        {
            return Some(link.uri.clone());
        }
        let cells = &row_cells.cells;
        let spans = url_spans(cells, cells.len());
        let &(start, len) = spans.iter().find(|(s, len)| col >= *s && col < s + len)?;
        let mut url = span_cells_text(cells, start, len);
        if url.starts_with("www.") {
            url.insert_str(0, "http://");
        }
        Some(url)
    }

    /// The menu's Copy item: copy the selection and close. Dimmed with
    /// no selection, where it no-ops but still closes.
    fn menu_copy(&mut self, _: &gpui::MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.menu_at = None;
        if let Some(text) = self.active().engine.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The menu's Open link item: what Ctrl+click on the link would do.
    fn menu_open_link(&mut self, _: &gpui::MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.menu_at = None;
        if let Some(url) = self.menu_link.take() {
            open_link(&url, cx);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The menu's Copy link item: the address, or for a file link the
    /// path, which is what a shell wants pasted.
    fn menu_copy_link(&mut self, _: &gpui::MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.menu_at = None;
        if let Some(url) = self.menu_link.take() {
            cx.write_to_clipboard(ClipboardItem::new_string(link_copy_text(&url)));
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The menu's Paste item: paste the clipboard into the shell.
    fn menu_paste(&mut self, _: &gpui::MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.menu_at = None;
        cx.stop_propagation();
        self.paste(cx);
    }

    fn on_mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // while the program owns the pointer, clicks are its input
        // (shift keeps local selection, the xterm convention)
        if self.active().engine.mouse_tracking() != MouseTracking::Off && !event.modifiers.shift {
            if let Some(button) = mouse_button_code(event.button) {
                let (row, col, _) =
                    self.cell_at(event.position.x.as_f32(), event.position.y.as_f32());
                self.active().engine.report_mouse(button, col, row, false);
            }
            return;
        }
        // a right-click opens the context menu at the pointer, unless
        // the program just took the click above
        self.link_tip = None;
        if event.button == MouseButton::Right {
            let (row, col, _) = self.cell_at(event.position.x.as_f32(), event.position.y.as_f32());
            self.menu_link = self.url_at(row, col);
            self.menu_at = Some((event.position.x.as_f32(), event.position.y.as_f32()));
            cx.notify();
            return;
        }
        // any other press while the menu is up closes it and is
        // consumed: the click never reaches selection or the shell
        if self.menu_at.take().is_some() {
            cx.notify();
            return;
        }
        // middle click: the primary selection pastes at the cursor, the
        // X11 habit (the program took the click above when it owns the
        // pointer)
        if event.button == MouseButton::Middle {
            self.paste_primary(cx);
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        let (row, col, edge) = self.cell_at(event.position.x.as_f32(), event.position.y.as_f32());
        self.hover = event.modifiers.control.then_some((row, col));
        self.down_cell = Some((row, col, edge));
        let mode = match event.click_count {
            2 => SelectMode::Word,
            3.. => SelectMode::Line,
            _ => SelectMode::Char,
        };
        let offset = self.active().engine.display_offset();
        self.active_mut().engine.begin_selection(
            GridPoint {
                line: row as i32 - offset as i32,
                column: col,
            },
            edge,
            mode,
        );
        self.selecting = true;
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // while the program owns the pointer, motion is its input:
        // 1002 reports drags, 1003 reports every move
        let tracking = self.active().engine.mouse_tracking();
        if tracking != MouseTracking::Off && !event.modifiers.shift {
            let forward = match tracking {
                MouseTracking::Motion => true,
                MouseTracking::Drag => event.pressed_button.is_some(),
                _ => false,
            };
            if forward {
                let (row, col, _) =
                    self.cell_at(event.position.x.as_f32(), event.position.y.as_f32());
                let base = event
                    .pressed_button
                    .and_then(mouse_button_code)
                    .unwrap_or(MOUSE_NONE);
                self.active()
                    .engine
                    .report_mouse(base + MOUSE_MOTION_FLAG, col, row, false);
            }
            // a mode landing mid-drag must not leave a stretched local
            // selection behind
            if self.selecting {
                self.selecting = false;
                self.down_cell = None;
                self.active_mut().engine.clear_selection();
                cx.notify();
            }
            return;
        }
        let (row, col, edge) = self.cell_at(event.position.x.as_f32(), event.position.y.as_f32());
        // the hint for a plain pointer over a link: Ctrl already shows
        // the hand, and a press or a drag is not a pointer at rest
        let tip_wanted =
            (!event.modifiers.control && event.pressed_button.is_none() && self.menu_at.is_none())
                .then(|| self.url_at(row, col))
                .flatten();
        match (tip_wanted, &self.link_tip) {
            (Some(url), Some((_, shown))) if url == *shown => {}
            (Some(url), _) => {
                self.link_tip = Some(((event.position.x.as_f32(), event.position.y.as_f32()), url));
                cx.notify();
            }
            (None, Some(_)) => {
                self.link_tip = None;
                cx.notify();
            }
            (None, None) => {}
        }
        let previous_hover = self.hover;
        // the link affordance rides the modifier: the underline and hand
        // cursor only show while ctrl is held, so a plain drag or stray
        // click never looks like a fireable link
        self.hover = event.modifiers.control.then_some((row, col));
        if self.hover != previous_hover {
            cx.notify();
        }
        if self.selecting {
            let offset = self.active().engine.display_offset();
            self.active_mut().engine.update_selection(
                GridPoint {
                    line: row as i32 - offset as i32,
                    column: col,
                },
                edge,
            );
            cx.notify();
        }
    }

    fn on_mouse_up(
        &mut self,
        event: &gpui::MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // while the program owns the pointer, releases are its input
        if self.active().engine.mouse_tracking() != MouseTracking::Off && !event.modifiers.shift {
            if let Some(button) = mouse_button_code(event.button) {
                let (row, col, _) =
                    self.cell_at(event.position.x.as_f32(), event.position.y.as_f32());
                self.active().engine.report_mouse(button, col, row, true);
            }
            return;
        }
        if event.button != MouseButton::Left || !self.selecting {
            return;
        }
        self.selecting = false;
        let (row, col, edge) = self.cell_at(event.position.x.as_f32(), event.position.y.as_f32());
        // a ctrl+click that stayed on one cell opens when that cell sits
        // in a URL: the modifier matches kitty, alacritty, and
        // gnome-terminal, and keeps a stray plain click from firing a
        // browser at whatever the screen printed; double and triple
        // clicks are word/line selection
        if event.click_count == 1
            && event.modifiers.control
            && self.down_cell == Some((row, col, edge))
            && let Some(url) = self.url_at(row, col)
        {
            open_link(&url, cx);
        }
        self.down_cell = None;
        self.active_mut().engine.finish_selection();
        // the finished selection lands on the primary selection (the
        // Linux convention: middle-click pastes it elsewhere), every
        // time, not behind the copy_on_select opt-in
        if let Some(text) = self.active().engine.selection_text()
            && !text.is_empty()
        {
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
        // the config's opt-in: a finished selection lands on the
        // clipboard by itself, like the terminal.app habit
        if self.theme.copy_on_select
            && let Some(text) = self.active().engine.selection_text()
            && !text.is_empty()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    fn on_wheel(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // a scroll dismisses the context menu like a click would
        if self.menu_at.take().is_some() {
            cx.notify();
        }
        let lines = match event.delta {
            ScrollDelta::Lines(point) => point.y,
            ScrollDelta::Pixels(point) => point.y.as_f32() / self.cell_h,
        };
        // while the program owns the pointer, the wheel is its input:
        // this is how an AI harness scrolls its own transcript (shift
        // keeps the local scrollback, the xterm convention)
        if self.active().engine.mouse_tracking() != MouseTracking::Off && !event.modifiers.shift {
            let (row, col, _) = self.cell_at(event.position.x.as_f32(), event.position.y.as_f32());
            let button = if lines < 0.0 {
                MOUSE_WHEEL_UP
            } else {
                MOUSE_WHEEL_DOWN
            };
            self.active().engine.report_mouse(button, col, row, false);
            return;
        }
        // a notch below one line still moves one line; the smooth
        // scroll's animation decides the rest (see ScrollAnim)
        if self.active().engine.alt_screen() {
            let lines = if lines.abs() < 1.0 {
                if lines < 0.0 { -1 } else { 1 }
            } else {
                lines.round() as i32
            }
            .clamp(-8, 8);
            if lines == 0 {
                return;
            }
            // full-screen programs own the viewport: wheel becomes arrows,
            // which is what they expect
            let key = if lines < 0 { "\x1b[A" } else { "\x1b[B" };
            let bytes = key.repeat(lines.unsigned_abs() as usize).into_bytes();
            self.active().engine.input(bytes);
        } else {
            // the smooth scroll: notches glide, touchpad deltas track
            // the finger and can fling. The tick task applies the
            // position; here only the target moves
            let history = self.active().engine.history_size();
            let cell_h = self.cell_h;
            let now = Instant::now();
            let anim = &mut self.active_mut().scroll;
            match event.delta {
                ScrollDelta::Lines(point) => {
                    let lines = if point.y.abs() < 1.0 {
                        -point.y.signum()
                    } else {
                        -point.y.round()
                    };
                    anim.wheel_lines(lines.clamp(-8.0, 8.0), history, now);
                }
                ScrollDelta::Pixels(point) => {
                    anim.wheel_pixels(-point.y.as_f32() / cell_h, history, now);
                }
            }
            self.kick_scroll(cx);
        }
        cx.notify();
    }

    /// Start (or re-start) the scroll animation task for one tab: a
    /// loop ticking at ~120 fps while the animation runs, applying the
    /// engine offset and the paint fraction, and stopping when the
    /// anim settles (or the tab closes, or a newer task took over).
    fn kick_scroll(&mut self, cx: &mut Context<Self>) {
        let (tab_id, generation) = {
            let tab = self.active_mut();
            tab.scroll_generation += 1;
            (tab.id, tab.scroll_generation)
        };
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        let Some(tab) = this.tabs.iter_mut().find(|tab| tab.id == tab_id) else {
                            return false;
                        };
                        if tab.scroll_generation != generation {
                            return false;
                        }
                        let history = tab.engine.history_size();
                        let (offset, frac, keep) = tab.scroll.tick(history, Instant::now());
                        tab.engine.scroll_to_offset(offset);
                        tab.scroll.frac = frac;
                        cx.notify();
                        keep
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }
}

/// The xterm button code for a gpui button; the wheel is not a
/// button here, it rides the wheel event.
fn mouse_button_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(MOUSE_LEFT),
        MouseButton::Middle => Some(MOUSE_MIDDLE),
        MouseButton::Right => Some(MOUSE_RIGHT),
        _ => None,
    }
}

/// One path as a single shell word: bare when every character is safe,
/// in single quotes otherwise. A `'` or a `\` is written outside the
/// quotes as `\'` or `\\`: fish reads both of those as escapes even
/// inside single quotes, so a quoted run holds neither, and bash, zsh,
/// and fish all read the result the same way. A path with a control
/// character, such as a newline, has no quoting all three share, so it
/// gets None.
fn shell_quote(path: &str) -> Option<String> {
    if path.chars().any(char::is_control) {
        return None;
    }
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-+,:@%=".contains(c);
    if !path.is_empty() && path.chars().all(safe) {
        return Some(path.to_string());
    }
    let mut word = String::new();
    let mut quoted = false;
    for c in path.chars() {
        if c == '\'' || c == '\\' {
            if quoted {
                word.push('\'');
                quoted = false;
            }
            word.push('\\');
            word.push(c);
        } else {
            if !quoted {
                word.push('\'');
                quoted = true;
            }
            word.push(c);
        }
    }
    if quoted {
        word.push('\'');
    }
    Some(word)
}

/// What a drop types: each path quoted, separated by spaces, with a
/// trailing space so the next word can follow. A path that is not
/// UTF-8, or holds a control character, is left out, since it cannot be
/// typed faithfully.
fn dropped_paths_text(paths: &[std::path::PathBuf]) -> Option<String> {
    let words: Vec<String> = paths
        .iter()
        .filter_map(|path| {
            let word = path.to_str().and_then(shell_quote);
            if word.is_none() {
                log::info!(
                    "kuma-term: not typing a dropped path it cannot quote: {}",
                    path.display()
                );
            }
            word
        })
        .collect();
    (!words.is_empty()).then(|| format!("{} ", words.join(" ")))
}

/// The bytes a paste sends: newlines become carriage returns (what the
/// shell's line discipline expects from a paste), and the bracketed
/// paste markers are stripped from the payload. The markers belong to
/// the emulator, not the clipboard: clipboard text carrying ESC[201~
/// would end the bracketed block mid-paste and run the rest as
/// ordinary keystrokes, with the trailing \r executing it at the
/// prompt. Kitty strips them for the same reason.
fn paste_payload(text: &str) -> Vec<u8> {
    let mut text = text.replace("\r\n", "\r").replace('\n', "\r");
    // until none is left: one pass over `ESC[20` `ESC[201~` `1~` would
    // leave the marker its removal put back together
    loop {
        let stripped = text.replace("\x1b[201~", "").replace("\x1b[200~", "");
        if stripped == text {
            return text.into_bytes();
        }
        text = stripped;
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Open a link: a `file://` one by the local rules (#202), anything
/// else through the platform's web-only opener.
fn open_link(url: &str, cx: &App) {
    if !url.starts_with("file://") {
        kuma_platform::open::url(url, cx);
        return;
    }
    match crate::links::resolve(url, cwd_host_is_local) {
        Ok(target) => crate::links::open(&target),
        Err(why) => log::info!("not opening {url}: {why:?}"),
    }
}

/// A folder report steers where new tabs start, so it counts only when
/// it names this machine. OSC 9;9 and a bare `file:///` name no host,
/// and an ssh session's remote shell could send either, so neither
/// counts. Local shells name their host: fish and Fedora's vte.sh both
/// send `file://<hostname>/...`.
fn cwd_report_is_local(host: Option<&str>) -> bool {
    host.is_some() && cwd_host_is_local(host)
}

/// A `file://` link's host: none means this machine, as it does for
/// `ls --hyperlink` and most tools. A link is opened only on a click,
/// and links.rs refuses programs and desktop files.
fn cwd_host_is_local(host: Option<&str>) -> bool {
    match host {
        None | Some("localhost") | Some("127.0.0.1") | Some("::1") => true,
        Some(host) => local_host().as_deref() == Some(host),
    }
}

/// A tab's status dot (OSC 7501): the one record the user should look
/// at, attention-first: failed beats waiting-for-you, which beats an
/// unseen result, which beats busy; idle and clear show nothing. The
/// colors are the theme's own ANSI: red for error, yellow for blocked,
/// green for done, and the plain foreground for working.
fn status_dot(records: &[StatusRecord], theme: &Theme) -> Option<crate::palette::Rgb8> {
    let best = records.iter().max_by_key(|record| match record.state {
        term_tap::ProgramState::Error => 5,
        term_tap::ProgramState::Blocked => 4,
        term_tap::ProgramState::Done => 2,
        term_tap::ProgramState::Working => 1,
        _ => 0,
    })?;
    match best.state {
        term_tap::ProgramState::Blocked => Some(theme.named[3]),
        term_tap::ProgramState::Error => Some(theme.named[1]),
        term_tap::ProgramState::Done => Some(theme.named[2]),
        term_tap::ProgramState::Working => Some(theme.foreground),
        _ => None,
    }
}

/// The dot on a tab: a program's own status first, since it says more,
/// then the bell, in the theme's color 4 (blue in most themes) (#207).
fn tab_dot(records: &[StatusRecord], bell: bool, theme: &Theme) -> Option<crate::palette::Rgb8> {
    status_dot(records, theme).or(bell.then_some(theme.named[4]))
}

/// What one bell does (#207): it marks a tab not in view, and asks niri
/// to mark an unfocused window urgent, once until it is focused again.
/// A bell in the tab in view of a focused window does nothing.
#[derive(Debug, PartialEq)]
struct BellRing {
    mark_tab: bool,
    ask_attention: bool,
}

fn bell_ring(tab_in_view: bool, window_focused: bool, already_asked: bool) -> BellRing {
    BellRing {
        mark_tab: !tab_in_view,
        ask_attention: !window_focused && !already_asked,
    }
}

/// Apply one program-status report to a tab's records: upsert the id's
/// record, or remove (with `clear`) the named record and everything
/// beneath it in the protocol's hierarchy.
fn apply_status(records: &mut Vec<StatusRecord>, status: &term_tap::ProgramStatus) {
    if status.state == term_tap::ProgramState::Clear {
        match &status.id {
            Some(id) => {
                let prefix = format!("{id}/");
                records.retain(|record| record.id != *id && !record.id.starts_with(&prefix));
            }
            None => records.clear(),
        }
        return;
    }
    let record = StatusRecord {
        id: status.id.clone().unwrap_or_default(),
        state: status.state,
    };
    match records.iter().position(|r| r.id == record.id) {
        Some(at) => records[at] = record,
        None => {
            if records.len() == STATUS_RECORDS_CAP {
                records.remove(0);
            }
            records.push(record);
        }
    }
}

/// The prompt's lifetime rule (OSC 133;A ends the transient states).
fn prompt_ends_records(records: &mut Vec<StatusRecord>) {
    records.retain(|record| {
        !matches!(
            record.state,
            term_tap::ProgramState::Working | term_tap::ProgramState::Blocked
        )
    });
}

/// This machine's hostname, via gethostname.
fn local_host() -> Option<String> {
    let mut buf = [0u8; 256];
    let written = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if written != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..end])
        .ok()
        .map(str::to_owned)
        .filter(|name| !name.is_empty())
}

/// What Copy link puts on the clipboard: a file link's path, any other
/// link as it is.
fn link_copy_text(url: &str) -> String {
    match term_tap::parse_file_uri(url) {
        // a path with a control character (a `%0a` in the link) would
        // run at a prompt when pasted, so the link is copied as it is
        Some((_, path)) if !path.chars().any(char::is_control) => path,
        _ => url.to_string(),
    }
}

/// The menu label for copying a link: a file link copies its path.
fn link_copy_label(url: &str) -> &'static str {
    if url.starts_with("file://") {
        "Copy path"
    } else {
        "Copy link"
    }
}

/// The hint over a link that Ctrl+click opens it, and where to: the
/// text of a link can say one address and lead to another. Just below
/// and right of where the pointer came onto the link.
fn link_tip(at: (f32, f32), target: &str, theme: &Theme) -> Div {
    let mut bg = hsla_of(theme.background);
    bg.a = 0.97;
    let mut ink = hsla_of(theme.foreground);
    ink.a *= 0.8;
    let mut border = hsla_of(theme.foreground);
    border.a *= 0.15;
    div()
        .absolute()
        .left(px(at.0 + 12.))
        .top(px(at.1 + 18.))
        .px(px(8.))
        .py(px(3.))
        .rounded(px(5.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(11.))
        .text_color(ink)
        .child(format!("Ctrl+click to open {}", shortened(target, 60)))
}

/// A link target cut to `max` characters, keeping its start (the
/// scheme and host say where it goes) and its end.
fn shortened(target: &str, max: usize) -> String {
    let count = target.chars().count();
    if count <= max {
        return target.to_string();
    }
    let head: String = target.chars().take(max * 2 / 3).collect();
    let tail: String = target
        .chars()
        .skip(count - (max - max * 2 / 3 - 1))
        .collect();
    format!("{head}…{tail}")
}

/// The right-click menu: Open link and Copy link when it opened over a
/// link, then Copy and Paste, anchored at the pointer.
/// Copy dims (and no-ops) when the grid holds no selection. The items
/// act on mouse-down and stop propagation, so the press never
/// reaches the terminal's own handlers, which would close the menu
/// under the click.
fn context_menu(
    at: (f32, f32),
    theme: &Theme,
    has_selection: bool,
    link: Option<&str>,
    cx: &Context<TerminalView>,
) -> Div {
    let mut bg = hsla_of(theme.background);
    bg.a = 0.97;
    let ink = hsla_of(theme.foreground);
    let mut dim = ink;
    dim.a *= 0.45;
    let mut border = ink;
    border.a *= 0.15;
    let copy_ink = if has_selection { ink } else { dim };
    div()
        .absolute()
        .left(px(at.0))
        .top(px(at.1))
        .min_w(px(120.))
        .flex()
        .flex_col()
        .py(px(4.))
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .when_some(link, |menu, link| {
            menu.child(
                div()
                    .id("menu-open-link")
                    .px(px(12.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .text_color(ink)
                    .child("Open link")
                    .on_mouse_down(MouseButton::Left, cx.listener(TerminalView::menu_open_link)),
            )
            .child(
                div()
                    .id("menu-copy-link")
                    .px(px(12.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .text_color(ink)
                    .child(link_copy_label(link))
                    .on_mouse_down(MouseButton::Left, cx.listener(TerminalView::menu_copy_link)),
            )
            .child(div().my(px(4.)).h(px(1.)).bg(border))
        })
        .child(
            div()
                .id("menu-copy")
                .px(px(12.))
                .py(px(4.))
                .text_size(px(12.))
                .text_color(copy_ink)
                .child("Copy")
                .on_mouse_down(MouseButton::Left, cx.listener(TerminalView::menu_copy)),
        )
        .child(
            div()
                .id("menu-paste")
                .px(px(12.))
                .py(px(4.))
                .text_size(px(12.))
                .text_color(ink)
                .child("Paste")
                .on_mouse_down(MouseButton::Left, cx.listener(TerminalView::menu_paste)),
        )
}

/// A folder a shell reported, if it still exists here: the report could
/// be stale (a deleted dir) or from a machine that has one at the same
/// path (the host check guards, but belt and braces).
fn existing_dir(reported: Option<&str>) -> Option<std::path::PathBuf> {
    let path = std::path::PathBuf::from(reported?);
    std::fs::metadata(&path)
        .is_ok_and(|meta| meta.is_dir())
        .then_some(path)
}

/// Where a new window starts: the folder a new tab would use, else home.
fn new_window_dir(
    inherited: Option<std::path::PathBuf>,
    home: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    inherited.or(home)
}

/// A close the person must confirm because a program still runs (#204).
#[derive(Clone, Debug, PartialEq)]
enum CloseAsk {
    /// One tab, by its session id, what runs in it, and its name when it
    /// is not the tab in view.
    Tab {
        id: u64,
        program: String,
        name: Option<String>,
    },
    /// The whole window: what runs, one name per busy tab, and how many
    /// tabs the window has.
    Window { programs: Vec<String>, tabs: usize },
}

/// The question and the detail line for a pending close.
fn close_question(ask: &CloseAsk) -> (String, String) {
    match ask {
        CloseAsk::Tab { program, name, .. } => {
            let question = match name {
                Some(name) => format!("Close the tab \u{201c}{name}\u{201d}?"),
                None => "Close this tab?".to_string(),
            };
            (question, format!("{program} is still running."))
        }
        CloseAsk::Window { programs, tabs } => {
            let detail = match programs.as_slice() {
                [one] if *tabs == 1 => format!("{one} is still running."),
                [one] => format!("{one} is still running in a tab."),
                many => format!("Programs are still running in {} tabs.", many.len()),
            };
            ("Close this window?".to_string(), detail)
        }
    }
}

/// The close question: a card like the clipboard's, with Close and
/// Cancel to click as well as the keys.
fn close_prompt(ask: &CloseAsk, theme: &Theme, cx: &Context<TerminalView>) -> Div {
    let mut bg = hsla_of(theme.background);
    bg.a = 0.97;
    let ink = hsla_of(theme.foreground);
    let mut dim = ink;
    dim.a *= 0.55;
    let mut border = ink;
    border.a *= 0.15;
    let (question, detail) = close_question(ask);
    let choice = |id: &'static str, label: &'static str, close: bool| {
        div()
            .id(id)
            .px(px(10.))
            .py(px(3.))
            .rounded(px(5.))
            .border_1()
            .border_color(border)
            .text_size(px(12.))
            .text_color(ink)
            .child(label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.answer_close(close, window, cx);
                }),
            )
    };
    div()
        .absolute()
        .bottom(px(12.))
        .right(px(12.))
        .max_w(px(420.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .child(div().text_size(px(12.)).text_color(ink).child(question))
        .child(div().text_size(px(12.)).text_color(dim).child(detail))
        .child(
            div()
                .flex()
                .gap(px(6.))
                .justify_end()
                .child(choice("close-cancel", "Cancel", false))
                .child(choice("close-confirm", "Close", true)),
        )
}

/// A program's OSC 52 request, waiting for the user's answer.
#[derive(Clone)]
struct ClipboardAsk {
    /// the stamp that keeps a spent timer from denying a newer ask
    id: u64,
    text: String,
    /// the asking tab's title, for the card
    from: String,
    since: std::time::Instant,
}

/// How long the card ignores y after it appears.
const CLIPBOARD_ASK_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// The OSC 52 confirm card, kitty's prompt in this terminal's own
/// skins: y allows the clipboard write, n or escape denies. A short
/// content preview rides along, so an informed click is possible
/// before the keystroke is. It names the tab that asked.
fn clipboard_prompt(ask: &ClipboardAsk, theme: &Theme) -> Div {
    let text = ask.text.as_str();
    let mut bg = hsla_of(theme.background);
    bg.a = 0.97;
    let ink = hsla_of(theme.foreground);
    let mut dim = ink;
    dim.a *= 0.55;
    let mut border = ink;
    border.a *= 0.15;
    let preview = clipboard_preview(text);
    div()
        .absolute()
        .bottom(px(12.))
        .right(px(12.))
        .max_w(px(420.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .child(div().text_size(px(12.)).text_color(ink).child(format!(
            "A program in “{}” asked to set the clipboard",
            ask.from
        )))
        .when(!preview.is_empty(), |card| {
            card.child(
                div()
                    .text_size(px(12.))
                    .text_color(dim)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(preview),
            )
        })
        .child(
            div()
                .text_size(px(12.))
                .text_color(dim)
                .child("y: allow, n: deny"),
        )
}

/// The prompt's content preview: control characters out, a head's
/// worth in, an ellipsis when cut.
fn clipboard_preview(text: &str) -> String {
    let head: String = text.chars().filter(|c| !c.is_control()).take(48).collect();
    if text.chars().filter(|c| !c.is_control()).count() > 48 {
        format!("{head}…")
    } else {
        head
    }
}

/// Where an input method types (#210).
#[derive(Clone, Copy, Debug, PartialEq)]
enum ImeTarget {
    /// The search bar's query.
    Search,
    /// The shell: what it types is sent as typing is.
    Shell,
}

impl TerminalView {
    /// None while a question waits for its y or n: those keys answer
    /// it, and nothing is typed.
    fn ime_target(&self) -> Option<ImeTarget> {
        if self.close_ask.is_some() || self.clipboard_ask.is_some() {
            return None;
        }
        Some(if self.active().search.is_some() {
            ImeTarget::Search
        } else {
            ImeTarget::Shell
        })
    }
}

impl kuma_platform::ime::ImeField for TerminalView {
    fn ime_state(&self, _cx: &App) -> Option<kuma_platform::ime::ImeState> {
        let before = match self.ime_target()? {
            ImeTarget::Search => self.active().search.as_ref()?.query.clone(),
            // the shell's line is the shell's: the input method sees
            // only what it composes
            ImeTarget::Shell => String::new(),
        };
        Some(kuma_platform::ime::ImeState {
            before,
            after: String::new(),
            composing: self.composing.clone(),
        })
    }

    fn ime_edit(
        &mut self,
        edit: kuma_platform::ime::ImeEdit,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.ime_target() else {
            return;
        };
        let text = match edit {
            kuma_platform::ime::ImeEdit::Compose(next) => {
                self.composing = next;
                return;
            }
            kuma_platform::ime::ImeEdit::Commit(text) => text,
        };
        match target {
            ImeTarget::Search => {
                if let Some(search) = self.active_mut().search.as_mut() {
                    search.query.push_str(&text);
                    self.query_edited(cx);
                }
            }
            ImeTarget::Shell => {
                // what typing does in on_key
                self.active_mut().engine.clear_selection();
                self.blink_visible = true;
                self.last_input = Instant::now();
                self.active().engine.input(text.into_bytes());
            }
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // the window is named after its active tab, so the dock's
        // window menu and the shell's switcher can tell terminals apart
        if let Some(tab) = self.tabs.get(self.active) {
            let home = std::env::var("HOME").ok();
            let title = window_title(tab.title.as_deref(), tab.cwd.as_deref(), home.as_deref());
            if title != self.window_title {
                window.set_window_title(&title);
                self.window_title = title;
            }
        }
        // the tab bar exists only while more than one session is open;
        // its height comes out of the grid's viewport, so opening the
        // first tab reflows the grid like a window resize would
        let tab_bar_h = (self.tabs.len() > 1).then_some(TAB_BAR_H);
        // fit the grid to the viewport: rounded-down cell counts, so the
        // last row and column never clip. The titlebar rides the total
        // too: its height comes out of the grid's viewport like the tab
        // bar's does, unless it folded away for the tile
        let viewport = window.viewport_size();
        let tiled = kuma_platform::titlebar::window_is_tiled(window) || self.niri_tiled;
        let bar_total = tab_bar_h.map(|h| h + 2.0).unwrap_or(0.0)
            + if !tiled {
                kuma_platform::titlebar::BAR_HEIGHT
            } else {
                0.0
            };
        let usable_w = (viewport.width - px(PADDING * 2.0)).as_f32().max(1.0);
        let usable_h = (viewport.height - px(PADDING * 2.0 + bar_total))
            .as_f32()
            .max(1.0);
        let want_cols = ((usable_w / self.cell_w).floor() as u16).max(2);
        let want_lines = ((usable_h / self.cell_h).floor() as u16).max(2);
        if want_cols != self.cols || want_lines != self.lines {
            self.cols = want_cols;
            self.lines = want_lines;
            // tabs share the window's geometry, background ones
            // included: their programs get the SIGWINCH now and are the
            // right size on reveal
            for tab in &mut self.tabs {
                tab.engine.resize(want_cols, want_lines);
            }
            cx.notify();
        }

        // the cursor: kitty's convention paints it hollow when the
        // window loses focus, and a blinking style holds steady while
        // the window cannot see it. The bake decision folds the same
        // facts so the block only restyles its cell when it would paint.
        let focused = window.is_window_active();
        // seen again: the next bell while away may ask for attention
        if focused {
            self.attention_asked = false;
        }
        let cursor_visible = focused && (!self.cursor_blinking || self.blink_visible);
        let snapshot = self.active_mut().engine.snapshot(cursor_visible);

        // a fresh blinking style starts lit, not mid-off
        if let Some(spot) = &snapshot.cursor {
            self.ime_spot = (spot.row, spot.col);
        }
        let blinking_now = snapshot.cursor.as_ref().is_some_and(|spot| spot.blinking);
        if blinking_now && !self.cursor_blinking {
            self.blink_visible = true;
        }
        self.cursor_blinking = blinking_now;
        self.window_active = focused;

        // the overlay the paint draws for the cursor, if any: the
        // block's colors ride the row's own cells, and the unfocused
        // window's hollow shape replaces whatever DECSCUSR asked for
        let cursor_overlay = snapshot.cursor.as_ref().and_then(|spot| {
            if !focused {
                return Some((spot.row, spot.col, CursorShape::HollowBlock));
            }
            if spot.blinking && !self.blink_visible {
                return None;
            }
            match spot.shape {
                CursorShape::Block | CursorShape::Hidden => None,
                shape => Some((spot.row, spot.col, shape)),
            }
        });

        let font_size = px(self.font_size_px);
        let rows: Vec<Arc<RowRender>> = snapshot
            .rows
            .iter()
            .map(|row| self.row_render(row))
            .collect();

        // the smooth scroll's slide: the tick set the engine offset to
        // the position's floor; the remainder slides the paint, and the
        // partially revealed row above comes straight from the grid
        let frac = self.active().scroll.frac;
        let (above, shift) = if frac > 0.0 {
            let above = self
                .active()
                .engine
                .row_above()
                .map(|row| self.row_render(&row));
            (above, frac * self.cell_h)
        } else {
            (None, 0.0)
        };

        // the link under the pointer, if any: an OSC 8 span first (the
        // program's own link), else a text-detected URL. The paint
        // underlines it and claims the pointing-hand cursor
        let url_hover = self.hover.and_then(|(row, col)| {
            let rendered = rows.get(row)?;
            let mut spans = rendered.links.iter().chain(&rendered.url_spans);
            spans
                .find(|(start, len)| col >= *start && col < start + len)
                .map(|&(start, len)| (row, start, len))
        });

        // scrollback search: project the buffer matches into viewport row
        // spans for this frame's paint
        let (search_spans, search_current) = match &self.active().search {
            Some(search) => search_view_spans(
                &search.matches,
                search.current,
                snapshot.display_offset,
                &snapshot.rows,
            ),
            None => (Vec::new(), Vec::new()),
        };

        // one div for interactivity, one canvas for the painted grid. No
        // flex layout in the paint path
        let grid_w = self.cols as f32 * self.cell_w;
        let grid = GridPaint {
            rows,
            above,
            shift,
            font_size,
            cell_w: self.cell_w,
            cell_h: self.cell_h,
            fg: self.theme.foreground,
            display_offset: snapshot.display_offset,
            selection: snapshot.selection,
            cursor: cursor_overlay,
            cursor_color: hsla_of(self.theme.cursor),
            url_hover,
            selection_color: {
                let mut color = hsla_of(self.theme.cursor);
                color.a *= 0.35;
                color
            },
            search: search_spans,
            search_color: {
                let mut color = hsla_of(self.theme.named[3]);
                color.a *= 0.30;
                color
            },
            search_current,
            search_current_color: {
                let mut color = hsla_of(self.theme.cursor);
                color.a *= 0.50;
                color
            },
        };
        let grid_h = snapshot.rows.len() as f32 * self.cell_h;
        // background alpha: the focused window shows the most wallpaper,
        // inactive windows dim toward solid for contrast
        let opacity = if window.is_window_active() {
            self.theme.background_opacity
        } else {
            self.theme.background_opacity_unfocused
        };
        let mut bg = hsla_of(self.theme.background);
        bg.a *= opacity;

        // the bar lifts one step above the grid: the same relationship
        // Koguma's sidebar and Kamuy's surface have to their window
        // floors, but pulled toward this theme's own foreground, so a
        // pasted kitty theme dresses the whole window, bar included.
        // The translucency rides along: the lifted bar keeps the
        // grid's alpha, so the one-step relationship holds over the
        // wallpaper too. The hairline and dim inks still derive from
        // the foreground at the tab bar's alphas
        let bar_bg = {
            let mut color = hsla_of(bar_background(self.theme.background, self.theme.foreground));
            color.a *= opacity;
            color
        };
        let bar_ink = {
            let mut color = hsla_of(self.theme.foreground);
            color.a *= 0.55;
            color
        };
        let bar_border = {
            let mut color = hsla_of(self.theme.foreground);
            color.a *= 0.15;
            color
        };
        let bar_hover = {
            let mut color = hsla_of(self.theme.foreground);
            color.a *= 0.07;
            color
        };

        let bar = self.active().search.as_ref().map(|search| {
            search_bar(
                search,
                self.composing.as_deref(),
                &self.theme,
                px(self.font_size_px),
                &self.font.family,
                kuma_platform::ime::anchor(cx.entity(), self.focus.clone()),
            )
        });
        // the shell's input method: its candidates open at the cursor,
        // and what it composes covers the cells there until it is typed
        let ime_shell = (self.ime_target() == Some(ImeTarget::Shell)).then(|| {
            let (row, col) = self.ime_spot;
            let mut bg = hsla_of(self.theme.background);
            bg.a = 1.0;
            div()
                .absolute()
                .left(px(col as f32 * self.cell_w))
                .top(px(row as f32 * self.cell_h))
                .min_w(px(self.cell_w))
                .h(px(self.cell_h))
                .font_family(self.font.family.clone())
                .text_size(px(self.font_size_px))
                .text_color(hsla_of(self.theme.foreground))
                .child(kuma_platform::ime::anchor(cx.entity(), self.focus.clone()))
                .children(self.composing.clone().map(|composing| {
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .bg(bg)
                        .underline()
                        .child(composing)
                }))
        });

        // the tab bar: one label per session, the focused one lit.
        // Left-click focuses, middle-click closes.
        let tab_bar = tab_bar_h.map(|h| {
            let theme = self.theme.clone();
            let focused = self.active;
            div()
                .flex()
                .h(px(h))
                .mb(px(2.0))
                .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                    let label = tab.title.clone().unwrap_or_else(|| "shell".to_string());
                    let is_active = ix == focused;
                    let mut bg = hsla_of(theme.foreground);
                    bg.a *= if is_active { 0.14 } else { 0.0 };
                    div()
                        .id(gpui::ElementId::NamedInteger("tab".into(), ix as u64))
                        .debug_selector(move || format!("tab-{ix}"))
                        .px_2()
                        .mr(px(2.0))
                        .flex()
                        .items_center()
                        .gap_1()
                        .rounded_sm()
                        .bg(bg)
                        .text_size(px(11.0))
                        .font_family(self.font.family.clone())
                        .text_color(hsla_of(theme.foreground))
                        .max_w(px(160.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .when(!is_active, |tab| {
                            tab.hover(|style| {
                                let mut hover = hsla_of(theme.foreground);
                                hover.a *= 0.07;
                                style.bg(hover)
                            })
                        })
                        // the title gives way, so a long one never
                        // pushes the dot out of the tab
                        .child(div().min_w_0().overflow_hidden().child(label))
                        .children(tab_dot(&tab.status_records, tab.bell, &theme).map(|rgb8| {
                            div()
                                .debug_selector(move || format!("tab-dot-{ix}"))
                                .flex_none()
                                .size(px(6.0))
                                .rounded_full()
                                .bg(hsla_of(rgb8))
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &gpui::MouseDownEvent, _, cx| {
                                // the grid's own handlers must not see
                                // this press: no phantom selection, no
                                // click reported into a running program
                                cx.stop_propagation();
                                this.switch_tab(ix, cx)
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Middle,
                            cx.listener(move |this, _: &gpui::MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.request_close_tab(ix, window, cx)
                            }),
                        )
                }))
        });

        // the CSD bar, when the window floats: a tile frames the
        // window already and the grid gets the bar's row back
        let titlebar = (!tiled).then(|| {
            let view = cx.entity().downgrade();
            kuma_platform::titlebar::bar_with_close(
                "Higuma".into(),
                window.window_controls(),
                kuma_platform::titlebar::TitlebarIcons::default(),
                kuma_platform::titlebar::TitlebarColors {
                    background: bar_bg.into(),
                    border: bar_border.into(),
                    title: bar_ink.into(),
                    ink: bar_ink.into(),
                    hover: bar_hover.into(),
                },
                Some(std::rc::Rc::new(
                    move |window: &mut Window, cx: &mut App| {
                        view.update(cx, |this, cx| this.request_close_window(window, cx))
                            .ok();
                    },
                )),
            )
        });

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(bg)
            .children(titlebar)
            .child(
                div()
                    .id("terminal")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .p(px(PADDING))
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::on_key))
                    .on_scroll(cx.listener(Self::on_wheel))
                    // all three buttons: local selection only ever uses the
                    // left, but a reporting program wants the others too
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
                    .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
                    .on_mouse_move(cx.listener(Self::on_mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                    .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
                    .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        // leaving the window must not leave a stale underline
                        if !hovered
                            && (this.hover.take().is_some() | this.link_tip.take().is_some())
                        {
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(|this, _event: &gpui::ClickEvent, window, cx| {
                        window.focus(&this.focus, cx);
                    }))
                    .on_drop(
                        cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| {
                            this.drop_paths(paths.paths(), window, cx);
                        }),
                    )
                    .children(tab_bar)
                    .child(
                        div()
                            .relative()
                            .w(px(grid_w))
                            .h(px(grid_h))
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, _, window, cx| grid.paint(bounds, window, cx),
                                )
                                .size_full(),
                            )
                            .children(ime_shell),
                    )
                    .when_some(self.close_ask.as_ref(), |root, ask| {
                        root.child(close_prompt(ask, &self.theme, cx))
                    })
                    .when_some(self.clipboard_ask.clone(), |root, ask| {
                        root.child(clipboard_prompt(&ask, &self.theme))
                    })
                    .when_some(self.menu_at, |root, at| {
                        root.child(context_menu(
                            at,
                            &self.theme,
                            self.active().engine.selection_text().is_some(),
                            self.menu_link.as_deref(),
                            cx,
                        ))
                    })
                    .when_some(
                        self.link_tip.clone().filter(|_| self.menu_at.is_none()),
                        |root, (at, target)| root.child(link_tip(at, &target, &self.theme)),
                    )
                    .when_some(bar, |root, bar| root.child(bar)),
            )
    }
}

/// A per-process random seed for the row hash: the row content is
/// attacker-controllable screen text, and Fx collisions are cheap to
/// construct offline. Seeding with an unpredictable value moves the
/// construction online, and the cache only lives for this process, so
/// nothing needs the seed stable across runs.
fn row_hash_seed() -> u64 {
    use std::hash::BuildHasher;
    static SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SEED.get_or_init(|| {
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
    })
}

/// Content hash of a row's cells. Every input build_row reads lives in the
/// cells (the engine resolves theme colors into them), so this is a sound
/// key for the RowRender cache, and a fortiori for the text hash contract
/// of gpui's line-layout cache: same hash implies the same text.
fn hash_row(row: &Row) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write_u64(row_hash_seed());
    hasher.write_usize(row.cells.len());
    for cell in &row.cells {
        hasher.write_u32(cell.c as u32);
        hasher.write_u8(cell.fg.0);
        hasher.write_u8(cell.fg.1);
        hasher.write_u8(cell.fg.2);
        hasher.write_u8(cell.bg.0);
        hasher.write_u8(cell.bg.1);
        hasher.write_u8(cell.bg.2);
        let flags = cell.bold as u8
            | (cell.italic as u8) << 1
            | (match cell.underline {
                Underline::None => 0,
                Underline::Straight => 1,
                Underline::Double => 2,
                Underline::Curly => 3,
                Underline::Dotted => 4,
                Underline::Dashed => 5,
            }) << 2
            | (cell.strikeout as u8) << 5
            | (cell.spacer as u8) << 6;
        hasher.write_u8(flags);
        // the underline's own color moves the hash when it is set
        if let Some(color) = cell.underline_color {
            hasher.write_u8(color.0);
            hasher.write_u8(color.1);
            hasher.write_u8(color.2);
        } else {
            hasher.write_u8(255);
        }
    }
    // the OSC 8 spans ride the key too: they paint hover affordances
    for link in &row.links {
        hasher.write_usize(link.start);
        hasher.write_usize(link.len);
        hasher.write(link.uri.as_bytes());
    }
    hasher.finish()
}

/// Measure the monospace cell from the real font: the shaped advance of `M`
/// for the width, its ascent plus descent for the height.
fn cell_metrics(
    font: &gpui::Font,
    font_size: Pixels,
    text_system: &WindowTextSystem,
) -> (f32, f32) {
    let layout = text_system.layout_line(
        "M",
        font_size,
        &[TextRun {
            len: 1,
            font: font.clone(),
            color: hsla_of(Rgb8(0, 0, 0)),
            background_color: None,
            underline: None,
            strikethrough: None,
        }],
        None,
    );
    let advance = layout.width.as_f32();
    let height = layout.ascent.as_f32() + layout.descent.as_f32();
    if advance > 0.0 && height > 0.0 {
        log::info!(
            "cell metrics: {advance:.2} x {height:.2}px at {}px",
            font_size.as_f32()
        );
        (advance, height)
    } else {
        warn!("font metrics came back empty; using a generic cell size");
        (8.0, font_size.as_f32() * 1.35)
    }
}

/// One painted row: the shaped text plus everything painted behind or
/// instead of it.
struct RowRender {
    text: String,
    runs: Vec<TextRun>,
    /// background rects, cell aligned: (column, length, color)
    bg_quads: Vec<(usize, usize, Rgb8)>,
    /// cells the vector layer draws
    glyphs: Vec<CellGlyph>,
    /// URLs in the row, cell aligned: (start column, length)
    url_spans: Vec<(usize, usize)>,
    /// OSC 8 hyperlinks in the row, cell aligned: (start column,
    /// length). The program's own links, a separate channel from the
    /// text-detected spans above.
    links: Vec<(usize, usize)>,
    /// Underlines gpui's text runs cannot paint (double, dotted,
    /// dashed): (start column, length, kind, color), painted as quads.
    underline_decorations: Vec<(usize, usize, Underline, Rgb8)>,
    /// where every cell lives in the display string: its byte offset,
    /// grid column, and columns covered. Paint snaps glyphs to these
    /// origins instead of trusting shaped advances, so a fallback font's
    /// metrics (emoji, CJK) can never drift the grid.
    cells: Vec<CellSpan>,
}

/// One cell's place in the display string.
#[derive(Clone, Copy)]
struct CellSpan {
    /// byte offset of the cell's text in RowRender.text
    byte: usize,
    /// grid column the cell starts at
    col: usize,
    /// columns the cell covers: 1, or 2 for a wide-char leader
    span: usize,
}

/// A cell the vector layer draws: grid column, the glyph, its color.
#[derive(Clone, Copy)]
struct CellGlyph {
    col: usize,
    ch: char,
    fg: Rgb8,
}

/// Merge a row of cells into one display string plus its paint lists.
///
/// Trailing default cells (plain spaces on the default background) are
/// dropped, spacer cells are skipped, and adjacent same-style cells merge
/// into one run. Runs split only on shaping style (font, fg, underline,
/// strikeout); backgrounds collect separately as cell-aligned quads, which
/// also keeps the quads exact across wide characters.
fn build_row(row: &Row, font: &gpui::Font, theme: &Theme) -> RowRender {
    let default_bg = theme.background;

    // last cell worth drawing
    let mut end = row.cells.len();
    while end > 0 {
        let cell = &row.cells[end - 1];
        if cell.spacer {
            end -= 1;
            continue;
        }
        let plain =
            cell.c == ' ' && cell.bg == default_bg && !cell.underline.is_some() && !cell.strikeout;
        if plain {
            end -= 1;
        } else {
            break;
        }
    }

    // grid column of every cell: a wide char leader counts two, its spacer
    // counts zero; everything else counts one
    let mut col_of = Vec::with_capacity(row.cells.len());
    let mut col = 0usize;
    for i in 0..row.cells.len() {
        col_of.push(col);
        let width = if row.cells[i].spacer {
            0
        } else if i + 1 < row.cells.len() && row.cells[i + 1].spacer {
            2
        } else {
            1
        };
        col += width;
    }

    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    let mut glyphs: Vec<CellGlyph> = Vec::new();
    let mut cells: Vec<CellSpan> = Vec::new();
    let mut bg_quads: Vec<(usize, usize, Rgb8)> = Vec::new();
    let mut underline_decorations: Vec<(usize, usize, Underline, Rgb8)> = Vec::new();
    // (bold, italic, underline, underline color, strikeout, fg) of the
    // run being built
    let mut current: Option<(bool, bool, Underline, Option<Rgb8>, bool, Rgb8)> = None;
    // (start column, length, color) of the open background run
    let mut bg_open: Option<(usize, usize, Rgb8)> = None;

    for i in 0..end {
        let cell = &row.cells[i];
        if cell.spacer {
            continue;
        }

        // extend or close the open background quad at this cell's start
        let bg_color = if cell.bg == default_bg {
            None
        } else {
            Some(cell.bg)
        };
        match (bg_open.as_ref().map(|&(_, _, c)| c), bg_color) {
            (Some(c), Some(color)) if c == color => {
                let open = bg_open.as_mut().unwrap();
                open.1 = col_of[i] + cell_width(&row.cells, i) - open.0;
            }
            (Some(_), Some(color)) => {
                if let Some((col, len, c)) = bg_open.take()
                    && len > 0
                {
                    bg_quads.push((col, len, c));
                }
                bg_open = Some((col_of[i], cell_width(&row.cells, i), color));
            }
            (Some(_), None) => {
                if let Some((col, len, c)) = bg_open.take()
                    && len > 0
                {
                    bg_quads.push((col, len, c));
                }
            }
            (None, Some(color)) => {
                bg_open = Some((col_of[i], cell_width(&row.cells, i), color));
            }
            (None, None) => {}
        }

        // box drawing, block elements, braille: drawn as vector quads on
        // top of the row; the text slot becomes a blank that still wears
        // the cell's background
        let drawn = if glyphs::is_vector_glyph(cell.c) && cell.fg != cell.bg {
            glyphs.push(CellGlyph {
                col: col_of[i],
                ch: cell.c,
                fg: cell.fg,
            });
            ' '
        } else {
            cell.c
        };
        text.push(drawn);
        cells.push(CellSpan {
            byte: text.len() - drawn.len_utf8(),
            col: col_of[i],
            span: cell_width(&row.cells, i),
        });

        let key = (
            cell.bold,
            cell.italic,
            cell.underline,
            cell.underline_color,
            cell.strikeout,
            cell.fg,
        );
        let len_in_text = drawn.len_utf8();
        match &mut current {
            Some(prev) if *prev == key => {
                runs.last_mut().unwrap().len += len_in_text;
                // a decoration run extends while its style holds
                if let Some(last) = underline_decorations.last_mut()
                    && matches!(
                        cell.underline,
                        Underline::Double | Underline::Dotted | Underline::Dashed
                    )
                    && last.0 + last.1 == col_of[i]
                    && last.2 == cell.underline
                    && last.3 == cell.underline_color.unwrap_or(cell.fg)
                {
                    last.1 += cell_width(&row.cells, i);
                }
            }
            _ => {
                current = Some(key);
                let fg = hsla_of(cell.fg);
                // the underline's own color wins; the foreground is the
                // classic default
                let underline_color = cell.underline_color.unwrap_or(cell.fg);
                // straight and curly paint inside the text run; the
                // other styles paint as quads (the run underline only
                // speaks straight and wavy)
                let underline = match cell.underline {
                    Underline::None => None,
                    Underline::Straight => Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(hsla_of(underline_color)),
                        wavy: false,
                    }),
                    Underline::Curly => Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(hsla_of(underline_color)),
                        wavy: true,
                    }),
                    style @ (Underline::Double | Underline::Dotted | Underline::Dashed) => {
                        underline_decorations.push((
                            col_of[i],
                            cell_width(&row.cells, i),
                            style,
                            underline_color,
                        ));
                        None
                    }
                };
                let strikethrough = cell.strikeout.then(|| gpui::StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(fg),
                });
                let cell_font = gpui::Font {
                    weight: if cell.bold {
                        FontWeight::BOLD
                    } else {
                        font.weight
                    },
                    style: if cell.italic {
                        FontStyle::Italic
                    } else {
                        font.style
                    },
                    ..font.clone()
                };
                runs.push(TextRun {
                    len: len_in_text,
                    font: cell_font,
                    color: fg,
                    background_color: None,
                    underline,
                    strikethrough,
                });
            }
        }
    }
    flush_bg_at_end(&mut bg_quads, bg_open.take());

    RowRender {
        text,
        runs,
        bg_quads,
        glyphs,
        url_spans: url_spans(&row.cells, end),
        links: row
            .links
            .iter()
            .map(|span| (span.start, span.len))
            .collect(),
        underline_decorations,
        cells,
    }
}

/// True when `c` may appear inside a URL run. Everything RFC 3986 allows
/// in a path or query, minus the brackets (they glue markdown links) and
/// quotes (they glue prose like www.example.com's; real URLs
/// percent-encode them). Trailing punctuation is handled by the trim,
/// not by exclusion.
fn is_url_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '-' | '.'
                | '_'
                | '~'
                | ':'
                | '/'
                | '?'
                | '#'
                | '@'
                | '!'
                | '$'
                | '&'
                | '*'
                | '+'
                | ','
                | ';'
                | '='
                | '%'
                | '('
        )
}

/// Characters trimmed off a URL run's end: a link inside a sentence does
/// not include the sentence's punctuation.
fn is_url_trailing(c: char) -> bool {
    matches!(
        c,
        '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '\'' | '"'
    )
}

/// The URL text of one span, read back from the row's cells.
fn span_cells_text(cells: &[RenderCell], start: usize, len: usize) -> String {
    let mut out = String::new();
    for cell in &cells[start..start + len] {
        if !cell.spacer {
            out.push(cell.c);
        }
    }
    out
}

/// URL spans as (start column, length) over the row's visible cells up to
/// `end`. A run starts at a scheme or a bare www. and extends over
/// URL-safe characters; runs are ASCII only, so length in characters is
/// length in columns.
fn url_spans(cells: &[RenderCell], end: usize) -> Vec<(usize, usize)> {
    const SCHEMES: [&str; 4] = ["https://", "http://", "file://", "mailto:"];

    // visible characters with their grid columns
    let mut chars: Vec<(char, usize)> = Vec::with_capacity(end);
    let mut col = 0usize;
    for i in 0..end {
        if cells[i].spacer {
            continue;
        }
        chars.push((cells[i].c, col));
        col += cell_width(cells, i);
    }

    let starts = |at: usize, pattern: &str| {
        pattern
            .chars()
            .enumerate()
            .all(|(k, pc)| chars.get(at + k).is_some_and(|&(c, _)| c == pc))
    };

    let mut spans = Vec::new();
    let mut at = 0usize;
    while at < chars.len() {
        let scheme = SCHEMES.iter().find(|s| starts(at, s));
        let bare_www = starts(at, "www.")
            && at
                .checked_sub(1)
                .is_none_or(|prev| !is_url_char(chars[prev].0));
        let head = scheme.map_or_else(|| bare_www.then_some(4), |s| Some(s.len()));
        if let Some(mut len) = head {
            while at + len < chars.len() && is_url_char(chars[at + len].0) {
                len += 1;
            }
            while len > head.unwrap() && is_url_trailing(chars[at + len - 1].0) {
                len -= 1;
            }
            spans.push((chars[at].1, len));
            at += len;
        } else {
            at += 1;
        }
    }
    spans
}

/// Push a finished background quad if it covers anything.
fn flush_bg_at_end(quads: &mut Vec<(usize, usize, Rgb8)>, open: Option<(usize, usize, Rgb8)>) {
    if let Some((col, len, color)) = open
        && len > 0
    {
        quads.push((col, len, color));
    }
}

/// The grid width this cell contributes, mirroring the col_of pass.
fn cell_width(cells: &[RenderCell], i: usize) -> usize {
    if cells[i].spacer {
        0
    } else if i + 1 < cells.len() && cells[i + 1].spacer {
        2
    } else {
        1
    }
}

/// Paint one row's text with every glyph snapped to its cell origin.
///
/// The row shapes once through gpui's hash-keyed layout cache, exactly as
/// before, but the shaped advances are not trusted: a fallback font's
/// glyph for an emoji or a CJK char carries that font's own advance,
/// which is never a whole number of cells. Each glyph paints at the
/// origin its CellSpan names instead, the way a terminal paints; a
/// ligature spanning several cells snaps to its first cell and keeps its
/// natural width. Underline and strikethrough paint cell-aligned for the
/// same reason, so they keep spanning whole cells under fallback text.
fn paint_row_text(
    row: &RowRender,
    x: Pixels,
    y: Pixels,
    cell_w: f32,
    cell_h: f32,
    font_size: Pixels,
    window: &mut Window,
) -> gpui::Result<()> {
    let shaped = window.text_system().shape_line(
        SharedString::from(row.text.clone()),
        font_size,
        &row.runs,
        None,
    );
    let padding_top = (cell_h - f32::from(shaped.ascent) - f32::from(shaped.descent)) / 2.0;
    let baseline = y + px(padding_top + f32::from(shaped.ascent));

    for run in &shaped.runs {
        for glyph in &run.glyphs {
            // combining marks re-use their base cell; a glyph whose byte
            // is mid-cluster cannot happen, clusters start at char bounds
            let Some(cell) = cell_for_byte(&row.cells, glyph.index) else {
                continue;
            };
            let at = point(
                x + px(cell.col as f32 * cell_w),
                baseline + glyph.position.y,
            );
            let painted = if glyph.is_emoji {
                window.paint_emoji(at, run.font_id, glyph.id, font_size)
            } else {
                let color = color_for_byte(&row.runs, glyph.index);
                window.paint_glyph(at, run.font_id, glyph.id, font_size, color)
            };
            if let Err(err) = painted {
                warn!("glyph paint failed: {err}");
            }
        }
    }

    // underline and strikethrough, cell aligned: runs are cell-aligned
    // (one starts at each cell that changes style), so a run's column
    // span runs from its first cell to its last cell's end
    let mut run_start = 0usize;
    let mut cell_ix = 0usize;
    for run in &row.runs {
        let run_end = run_start + run.len;
        while cell_ix < row.cells.len() && row.cells[cell_ix].byte < run_start {
            cell_ix += 1;
        }
        if (run.underline.is_some() || run.strikethrough.is_some())
            && let Some(first) = row.cells.get(cell_ix)
        {
            let mut last_ix = cell_ix;
            while last_ix + 1 < row.cells.len() && row.cells[last_ix + 1].byte < run_end {
                last_ix += 1;
            }
            let last = &row.cells[last_ix];
            let left = x + px(first.col as f32 * cell_w);
            let width = px(((last.col + last.span - first.col) as f32) * cell_w);
            if let Some(style) = &run.underline {
                let underline_y = y + underline_y_offset(px(cell_h), shaped.ascent, shaped.descent);
                window.paint_underline(point(left, underline_y), width, style);
            }
            if let Some(style) = &run.strikethrough {
                let mid_y = y + px((f32::from(shaped.ascent) * 0.5
                    + padding_top
                    + f32::from(shaped.ascent))
                    * 0.5);
                window.paint_strikethrough(point(left, mid_y), width, style);
            }
        }
        run_start = run_end;
    }
    Ok(())
}

/// The CellSpan a shaped glyph belongs to: the last cell whose text byte
/// is at or before the glyph's cluster start. Cells are byte-ordered, so
/// this is a binary search.
fn cell_for_byte(cells: &[CellSpan], byte: usize) -> Option<&CellSpan> {
    let ix = cells.partition_point(|cell| cell.byte <= byte);
    let ix = ix.checked_sub(1)?;
    let cell = &cells[ix];
    (cell.byte <= byte).then_some(cell)
}

/// The foreground color of the run covering a text byte. Runs are
/// byte-ordered and contiguous.
fn color_for_byte(runs: &[TextRun], byte: usize) -> gpui::Hsla {
    let mut start = 0usize;
    for run in runs {
        if byte < start + run.len {
            return run.color;
        }
        start += run.len;
    }
    runs.last().map(|run| run.color).unwrap_or_else(gpui::black)
}

/// Project buffer-coordinate matches into viewport row spans for the
/// paint pass: (all matches, the cycled match). A match wrapping rows
/// expands into one span per covered row; a span's tail grows over a
/// wide char's spacer so the whole glyph highlights. Off-viewport rows
/// drop out; scrolling re-projects the same matches next frame.
fn search_view_spans(
    matches: &[SearchMatch],
    current: usize,
    offset: usize,
    rows: &[Arc<Row>],
) -> (Vec<SelectSpan>, Vec<SelectSpan>) {
    let screen_lines = rows.len();
    if screen_lines == 0 {
        return (Vec::new(), Vec::new());
    }
    let last_col = rows[0].cells.len().saturating_sub(1);
    let mut all = Vec::new();
    let mut focused = Vec::new();
    for (mi, hit) in matches.iter().enumerate() {
        for line in hit.from.line..=hit.to.line {
            let row = line + offset as i32;
            if row < 0 || row as usize >= screen_lines {
                continue;
            }
            let start = if line == hit.from.line {
                hit.from.column
            } else {
                0
            };
            let end = if line == hit.to.line {
                hit.to.column
            } else {
                last_col
            };
            let start = start.min(last_col);
            let mut end = end.min(last_col);
            let cells = &rows[row as usize].cells;
            if cells.get(end + 1).is_some_and(|c| c.spacer) {
                end += 1;
            }
            if end < start {
                continue;
            }
            let span = SelectSpan {
                row: row as usize,
                start,
                len: end - start + 1,
            };
            if mi == current {
                focused.push(span);
            } else {
                all.push(span);
            }
        }
    }
    (all, focused)
}

/// The floating search bar: a solid strip over the bottom row with the
/// query, a cursor mark, and the match status. No grid row is reserved,
/// so opening it never reflows the terminal. A `regex` badge marks the
/// pattern mode; the stored bad-pattern flag names a rejected pattern
/// inline, no per-frame DFA build.
fn search_bar(
    search: &SearchState,
    composing: Option<&str>,
    theme: &Theme,
    font_size: Pixels,
    family: &gpui::SharedString,
    ime_anchor: impl IntoElement,
) -> gpui::AnyElement {
    let status = if search.query.is_empty() {
        "type to search".to_string()
    } else if search.bad_pattern {
        "bad pattern".to_string()
    } else if search.stale {
        "…".to_string()
    } else if search.matches.is_empty() {
        "no matches".to_string()
    } else {
        format!("{}/{}", search.current + 1, search.matches.len())
    };
    let mut bg = hsla_of(theme.background);
    bg.a = 1.0;
    let mut dim = hsla_of(theme.foreground);
    dim.a *= 0.6;
    let (badge_color, badge_text) = if search.regex {
        (hsla_of(theme.cursor), "regex")
    } else {
        (dim, "text")
    };
    div()
        .absolute()
        .bottom(px(0.0))
        .left(px(PADDING))
        .flex()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(hsla_of(theme.foreground))
        .bg(bg)
        .font_family(family.clone())
        .text_size(font_size)
        .text_color(hsla_of(theme.foreground))
        .child(ime_anchor)
        .child(
            div()
                .flex()
                .child(search.query.clone())
                .children(composing.map(|composing| div().underline().child(composing.to_string())))
                .child("\u{258e}"),
        )
        .child(div().text_color(badge_color).child(badge_text))
        .child(div().text_color(dim).child(status))
        .into_any_element()
}

/// The whole visible grid, painted directly: run backgrounds and vector
/// glyphs as quads, each row's text shaped and painted. No flex layout in
/// the hot path, and the data is rebuilt from the engine snapshot every
/// frame.
/// Bucket a wash's spans per viewport row: the paint walks one row's
/// bucket instead of filtering every span against every row, which
/// made a lit screen's paint O(rows x spans).
fn spans_by_row(spans: &[SelectSpan], rows: usize) -> Vec<Vec<(usize, usize)>> {
    let mut buckets: Vec<Vec<(usize, usize)>> = vec![Vec::new(); rows];
    for span in spans {
        if let Some(bucket) = buckets.get_mut(span.row) {
            bucket.push((span.start, span.len));
        }
    }
    buckets
}

struct GridPaint {
    rows: Vec<Arc<RowRender>>,
    /// The row above the viewport's top (the partial row a mid-slide
    /// frame reveals), painted first at [shift - cell_h, shift).
    above: Option<Arc<RowRender>>,
    /// The slide, in pixels: every row paints this far down. Zero
    /// outside an animation.
    shift: f32,
    font_size: Pixels,
    cell_w: f32,
    cell_h: f32,
    fg: Rgb8,
    display_offset: usize,
    /// selection highlight, viewport row spans
    selection: Vec<SelectSpan>,
    selection_color: gpui::Hsla,
    /// search highlights: every visible match, then the cycled one
    search: Vec<SelectSpan>,
    search_color: gpui::Hsla,
    search_current: Vec<SelectSpan>,
    search_current_color: gpui::Hsla,
    /// the hovered URL: (row, start column, length), empty when the
    /// pointer is not over a link
    url_hover: Option<(usize, usize, usize)>,
    /// the cursor overlay this frame: row, column, and the resolved
    /// shape (hollow when the window lost focus). The block's colors
    /// ride the row's own cells, so it needs no overlay; a blink phase
    /// in the off position leaves None here.
    cursor: Option<(usize, usize, CursorShape)>,
    cursor_color: gpui::Hsla,
}
impl GridPaint {
    fn paint(self, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut App) {
        let origin = bounds.origin;
        // a slide paints rows outside the grid's own bounds (the
        // partially revealed row pokes above the top edge): the layer
        // clips the whole paint to the grid rect, so nothing bleeds
        // into the padding or the tab bar
        window.paint_layer(|window| {
            // the washes bucket per row once, at paint start: filtering
            // every span against every row made the paint O(rows x spans)
            // when a selection or a search lit up the screen
            let selection = spans_by_row(&self.selection, self.rows.len());
            let search = spans_by_row(&self.search, self.rows.len());
            let search_current = spans_by_row(&self.search_current, self.rows.len());
            let base_y = origin.y + px(self.shift);

            // the revealed row above: its bottom `shift` pixels sit in
            // the strip the first row vacated. No washes, no cursor,
            // no hover: those are viewport-row things.
            if let Some(above) = &self.above {
                paint_row(
                    above,
                    origin.x,
                    base_y - px(self.cell_h),
                    self.cell_w,
                    self.cell_h,
                    self.font_size,
                    &[],
                    self.selection_color,
                    &[],
                    self.search_color,
                    &[],
                    self.search_current_color,
                    None,
                    self.cursor_color,
                    None,
                    self.fg,
                    window,
                );
            }
            for (iy, row) in self.rows.iter().enumerate() {
                let row_y = base_y + px(iy as f32 * self.cell_h);
                paint_row(
                    row,
                    origin.x,
                    row_y,
                    self.cell_w,
                    self.cell_h,
                    self.font_size,
                    &selection[iy],
                    self.selection_color,
                    &search[iy],
                    self.search_color,
                    &search_current[iy],
                    self.search_current_color,
                    self.cursor.filter(|(crow, _, _)| *crow == iy),
                    self.cursor_color,
                    self.url_hover.filter(|(hover_row, _, _)| *hover_row == iy),
                    self.fg,
                    window,
                );
            }
        });

        // the pointing hand over the hovered link: a hitbox exactly the
        // span's cell rect, so the cursor reverts the moment the pointer
        // leaves it (or the link scrolls away). The slide shifts the
        // rows under the pointer, the hitbox with them.
        if let Some((row, start, len)) = self.url_hover {
            let rect = Bounds::new(
                point(
                    origin.x + px(start as f32 * self.cell_w),
                    origin.y + px(self.shift + row as f32 * self.cell_h),
                ),
                size(px(len as f32 * self.cell_w), px(self.cell_h)),
            );
            let hitbox = window.insert_hitbox(rect, gpui::HitboxBehavior::Normal);
            window.set_cursor_style(gpui::CursorStyle::PointingHand, &hitbox);
        }

        // scrolled back into history: a thin edge mark, since the
        // viewport no longer shows the live grid
        if self.display_offset > 0 {
            let quad_bounds = Bounds::new(
                point(origin.x + bounds.size.width - px(3.0), origin.y),
                size(px(3.0), bounds.size.height),
            );
            window.paint_quad(fill(quad_bounds, hsla_of(self.fg.scale(0.4))));
        }
    }
}

/// One row's paint: backgrounds, washes, vector glyphs, the text, the
/// cursor overlay when it sits here, the hover underline and the
/// quad-painted underline styles. `row_y` is the row's pixel top, the
/// slide's shift folded in by the caller; the washes and the cursor
/// ride the row's viewport index through the caller's filtering (empty
/// slices and a `None` cursor for the revealed row above, which is
/// none of the viewport's business).
#[allow(clippy::too_many_arguments)]
fn paint_row(
    row: &RowRender,
    x_origin: Pixels,
    row_y: Pixels,
    cell_w: f32,
    cell_h: f32,
    font_size: Pixels,
    selection: &[(usize, usize)],
    selection_color: gpui::Hsla,
    search: &[(usize, usize)],
    search_color: gpui::Hsla,
    search_current: &[(usize, usize)],
    search_current_color: gpui::Hsla,
    cursor: Option<(usize, usize, CursorShape)>,
    cursor_color: gpui::Hsla,
    url_hover: Option<(usize, usize, usize)>,
    fg: Rgb8,
    window: &mut Window,
) {
    // run backgrounds, cell aligned
    for &(col, len, color) in &row.bg_quads {
        let quad_bounds = Bounds::new(
            point(x_origin + px(col as f32 * cell_w), row_y),
            size(px(len as f32 * cell_w), px(cell_h)),
        );
        window.paint_quad(fill(quad_bounds, hsla_of(color)));
    }

    // the selection wash sits over cell backgrounds, under text
    for &(start, len) in selection {
        let quad_bounds = Bounds::new(
            point(x_origin + px(start as f32 * cell_w), row_y),
            size(px(len as f32 * cell_w), px(cell_h)),
        );
        window.paint_quad(fill(quad_bounds, selection_color));
    }

    // search washes at the same depth: dim over every visible match,
    // strong over the one enter is parked on
    for &(start, len) in search {
        let quad_bounds = Bounds::new(
            point(x_origin + px(start as f32 * cell_w), row_y),
            size(px(len as f32 * cell_w), px(cell_h)),
        );
        window.paint_quad(fill(quad_bounds, search_color));
    }
    for &(start, len) in search_current {
        let quad_bounds = Bounds::new(
            point(x_origin + px(start as f32 * cell_w), row_y),
            size(px(len as f32 * cell_w), px(cell_h)),
        );
        window.paint_quad(fill(quad_bounds, search_current_color));
    }

    // vector glyphs: box drawing, block elements, braille
    for g in &row.glyphs {
        for (x, y, w, h) in glyphs::cell_rects(g.ch, cell_w, cell_h) {
            let quad_bounds = Bounds::new(
                point(x_origin + px(g.col as f32 * cell_w + x), row_y + px(y)),
                size(px(w), px(h)),
            );
            window.paint_quad(fill(quad_bounds, hsla_of(g.fg)));
        }
    }

    // the text itself: every glyph snapped to its cell's left edge, so
    // a fallback font's own advances can never drift the grid (see
    // paint_row_text)
    if !row.text.is_empty()
        && let Err(err) = paint_row_text(row, x_origin, row_y, cell_w, cell_h, font_size, window)
    {
        warn!("row paint failed: {err}");
    }

    // the cursor overlay: beam, underline, and the unfocused hollow
    // stroke; the block paints through the row's own baked cell colors
    // and needs nothing here
    if let Some((_crow, ccol, shape)) = cursor {
        let cell_x = x_origin + px(ccol as f32 * cell_w);
        match shape {
            CursorShape::Beam => {
                let quad_bounds = Bounds::new(point(cell_x, row_y), size(px(2.0), px(cell_h)));
                window.paint_quad(fill(quad_bounds, cursor_color));
            }
            CursorShape::Underline => {
                let h = (cell_h / 10.0).max(2.0);
                let quad_bounds = Bounds::new(
                    point(cell_x, row_y + px(cell_h - h)),
                    size(px(cell_w), px(h)),
                );
                window.paint_quad(fill(quad_bounds, cursor_color));
            }
            CursorShape::HollowBlock => {
                // a 1px stroke around the cell, four quads
                let stroke = 1.0;
                for (x, y, w, h) in [
                    (0.0, 0.0, cell_w, stroke),
                    (0.0, cell_h - stroke, cell_w, stroke),
                    (0.0, 0.0, stroke, cell_h),
                    (cell_w - stroke, 0.0, stroke, cell_h),
                ] {
                    let quad_bounds =
                        Bounds::new(point(cell_x + px(x), row_y + px(y)), size(px(w), px(h)));
                    window.paint_quad(fill(quad_bounds, cursor_color));
                }
            }
            CursorShape::Block | CursorShape::Hidden => {}
        }
    }

    // the hovered URL: underline under its columns
    if let Some((_, start, len)) = url_hover {
        let quad_bounds = Bounds::new(
            point(
                x_origin + px(start as f32 * cell_w),
                row_y + px(cell_h - 2.0),
            ),
            size(px(len as f32 * cell_w), px(1.5)),
        );
        window.paint_quad(fill(quad_bounds, hsla_of(fg)));
    }

    // the underlines gpui's runs cannot paint: double is two lines,
    // dotted and dashed are segments along the baseline
    for &(start, len, kind, color) in &row.underline_decorations {
        let width = len as f32 * cell_w;
        let x = x_origin + px(start as f32 * cell_w);
        match kind {
            Underline::Double => {
                for dy in [cell_h - 3.5, cell_h - 1.5] {
                    let quad_bounds =
                        Bounds::new(point(x, row_y + px(dy)), size(px(width), px(1.2)));
                    window.paint_quad(fill(quad_bounds, hsla_of(color)));
                }
            }
            Underline::Dotted | Underline::Dashed => {
                // 2-on/2-off and 4-on/2-off, aligned to the row
                let on: f32 = if kind == Underline::Dotted { 2.0 } else { 4.0 };
                let step = on + 2.0;
                let mut at = 0.0;
                while at < width {
                    let seg = on.min(width - at);
                    let quad_bounds = Bounds::new(
                        point(x + px(at), row_y + px(cell_h - 2.0)),
                        size(px(seg), px(1.5)),
                    );
                    window.paint_quad(fill(quad_bounds, hsla_of(color)));
                    at += step;
                }
            }
            Underline::None | Underline::Straight | Underline::Curly => {}
        }
    }
}

/// The longest window title passed on: the compositor, the dock and the
/// switcher all cut it shorter anyway.
const WINDOW_TITLE_MAX: usize = 120;

/// A window's title: the title the shell set, else its folder with the
/// home folder as `~`, else the app's name. The shell's title is any
/// program's output (a `cat` of a crafted file can set it), so control
/// characters are dropped and it is capped, as the tab label does.
fn window_title(title: Option<&str>, cwd: Option<&str>, home: Option<&str>) -> String {
    if let Some(title) = title.map(clean_title).filter(|title| !title.is_empty()) {
        return title;
    }
    let Some(cwd) = cwd.filter(|cwd| !cwd.is_empty()) else {
        return "Higuma".to_string();
    };
    // a program reports the folder too, so it gets the same cleaning
    clean_title(&match home.and_then(|home| cwd.strip_prefix(home)) {
        Some("") => "~".to_string(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => cwd.to_string(),
    })
}

/// Text a program sent, made fit to show: no control characters, no
/// spaces at the ends, and at most WINDOW_TITLE_MAX characters. The
/// tab label, the close question, and the window title all use it.
fn clean_title(title: &str) -> String {
    let printable: String = title.chars().filter(|c| !c.is_control()).collect();
    let printable = printable.trim();
    if printable.chars().count() > WINDOW_TITLE_MAX {
        let mut cut: String = printable.chars().take(WINDOW_TITLE_MAX).collect();
        cut.push('…');
        cut
    } else {
        printable.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn a_folder_report_without_a_host_does_not_steer_new_tabs() {
        assert!(!cwd_report_is_local(None));
        assert!(cwd_report_is_local(Some("localhost")));
        assert!(!cwd_report_is_local(Some("elsewhere.example")));
        // a link with no host still opens locally
        assert!(cwd_host_is_local(None));
    }

    #[test]
    fn titles_and_folders_from_programs_are_cleaned() {
        let long = "x".repeat(WINDOW_TITLE_MAX + 50);
        let cleaned = clean_title(&format!("line1\nline2\x1b[31m{long}"));
        assert!(!cleaned.chars().any(char::is_control));
        assert!(cleaned.chars().count() <= WINDOW_TITLE_MAX + 1);
        // the folder branch of the window title, from OSC 7
        assert_eq!(
            window_title(None, Some("/tmp/\nFAKE\x1b[31m"), None),
            "/tmp/FAKE[31m"
        );
    }

    fn theme() -> Theme {
        Theme::builtin()
    }

    fn status(state: term_tap::ProgramState, id: Option<&str>) -> term_tap::ProgramStatus {
        term_tap::ProgramStatus {
            state,
            id: id.map(str::to_owned),
            kind: None,
            progress: None,
            app: None,
            message: None,
        }
    }

    #[test]
    fn program_status_records_upsert_and_clear() {
        let mut records = Vec::new();
        apply_status(&mut records, &status(term_tap::ProgramState::Working, None));
        apply_status(
            &mut records,
            &status(term_tap::ProgramState::Working, Some("deploy")),
        );
        assert_eq!(records.len(), 2);
        // a re-report on the same id replaces, never duplicates
        apply_status(&mut records, &status(term_tap::ProgramState::Done, None));
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].state, term_tap::ProgramState::Done);
        // clear removes the named record and everything beneath it
        apply_status(
            &mut records,
            &status(term_tap::ProgramState::Working, Some("deploy/eu")),
        );
        apply_status(
            &mut records,
            &status(term_tap::ProgramState::Clear, Some("deploy")),
        );
        assert!(
            records
                .iter()
                .all(|record| record.id != "deploy" && record.id != "deploy/eu")
        );
        apply_status(&mut records, &status(term_tap::ProgramState::Clear, None));
        assert!(records.is_empty());
    }

    #[test]
    fn a_new_prompt_ends_the_transient_states_only() {
        let mut records = vec![
            StatusRecord {
                id: String::new(),
                state: term_tap::ProgramState::Working,
            },
            StatusRecord {
                id: "side".into(),
                state: term_tap::ProgramState::Blocked,
            },
            StatusRecord {
                id: "done".into(),
                state: term_tap::ProgramState::Done,
            },
            StatusRecord {
                id: "bad".into(),
                state: term_tap::ProgramState::Error,
            },
        ];
        prompt_ends_records(&mut records);
        let states: Vec<_> = records.iter().map(|r| r.state).collect();
        assert_eq!(
            states,
            vec![term_tap::ProgramState::Done, term_tap::ProgramState::Error]
        );
    }

    #[test]
    fn a_notch_glides_to_its_target_and_lands_on_a_row() {
        let mut anim = ScrollAnim::default();
        let t0 = Instant::now();
        anim.wheel_lines(3.0, 100, t0);
        // the glide: progress without reaching, until it settles
        let (offset, frac, keep) = anim.tick(100, t0 + Duration::from_millis(8));
        assert!(keep);
        assert!(offset <= 3);
        let _ = frac;
        let mut ticks = 0;
        loop {
            let (offset, frac, keep) = anim.tick(100, t0 + Duration::from_millis(8 * (ticks + 2)));
            ticks += 1;
            if !keep {
                assert_eq!((offset, frac), (3, 0.0));
                break;
            }
            assert!(ticks < 1000, "the glide never settled");
        }
    }

    #[test]
    fn a_fling_keeps_going_then_snaps_to_a_row() {
        let mut anim = ScrollAnim::default();
        // a fast upward fling: five touchpad events, 4 lines each,
        // 10ms apart (negative pixel y is wheel up, back into history)
        let t0 = Instant::now();
        for i in 0..5 {
            anim.wheel_pixels(4.0, 500, t0 + Duration::from_millis(i * 10));
        }
        assert!(anim.vel > 10.0, "the fling must estimate a velocity");
        // quiet now: momentum carries the target past the last event
        let mut ticks = 0;
        let mut farthest = 0.0f32;
        loop {
            let (_, frac, keep) = anim.tick(
                500,
                t0 + Duration::from_millis(50) + Duration::from_millis(8 * (ticks + 1)),
            );
            ticks += 1;
            farthest = farthest.max(anim.target);
            if !keep {
                // the rest is a real row, not the fling's fractional tail
                assert_eq!(frac, 0.0);
                break;
            }
            assert!(ticks < 2000, "the momentum never died");
        }
        // the momentum carried the position past the finger's 20 lines
        assert!(farthest > 20.0, "no momentum: stopped at {farthest}");
        assert!(farthest <= 500.0);
    }

    #[test]
    fn the_scroll_clamps_at_the_buffers_top() {
        let mut anim = ScrollAnim::default();
        let t0 = Instant::now();
        anim.wheel_lines(50.0, 5, t0);
        let mut ticks = 0;
        loop {
            let (offset, _, keep) = anim.tick(5, t0 + Duration::from_millis(8 * (ticks + 1)));
            ticks += 1;
            if !keep {
                assert_eq!(offset, 5);
                break;
            }
            assert!(ticks < 1000);
        }
    }

    #[test]
    fn a_programmatic_jump_forgets_the_glide() {
        let mut anim = ScrollAnim::default();
        let t0 = Instant::now();
        anim.wheel_lines(10.0, 100, t0);
        anim.reset(2);
        assert_eq!(anim.pos, 2.0);
        assert_eq!(anim.target, 2.0);
        assert_eq!(anim.frac, 0.0);
        // and the next tick has nothing to do
        let (offset, frac, keep) = anim.tick(100, t0 + Duration::from_millis(8));
        assert!(!keep);
        assert_eq!((offset, frac), (2, 0.0));
    }

    #[test]
    fn the_status_dot_is_attention_first() {
        let t = theme();
        let mut records = vec![StatusRecord {
            id: String::new(),
            state: term_tap::ProgramState::Done,
        }];
        assert_eq!(status_dot(&records, &t), Some(t.named[2]));
        // blocked outranks done
        records.push(StatusRecord {
            id: "ask".into(),
            state: term_tap::ProgramState::Blocked,
        });
        assert_eq!(status_dot(&records, &t), Some(t.named[3]));
        // error outranks blocked
        records.push(StatusRecord {
            id: "boom".into(),
            state: term_tap::ProgramState::Error,
        });
        assert_eq!(status_dot(&records, &t), Some(t.named[1]));
        // idle alone shows nothing
        records.clear();
        records.push(StatusRecord {
            id: String::new(),
            state: term_tap::ProgramState::Idle,
        });
        assert_eq!(status_dot(&records, &t), None);
        assert_eq!(status_dot(&[], &t), None);
    }

    #[test]
    fn washes_bucket_per_row_for_the_paint() {
        let spans = vec![
            SelectSpan {
                row: 0,
                start: 1,
                len: 2,
            },
            SelectSpan {
                row: 2,
                start: 0,
                len: 5,
            },
            SelectSpan {
                row: 0,
                start: 9,
                len: 1,
            },
            // a span past the bucket count drops: the paint never
            // indexes a row the frame does not have
            SelectSpan {
                row: 9,
                start: 0,
                len: 1,
            },
        ];
        let buckets = spans_by_row(&spans, 3);
        assert_eq!(buckets[0], vec![(1, 2), (9, 1)]);
        assert!(buckets[1].is_empty());
        assert_eq!(buckets[2], vec![(0, 5)]);
    }

    #[test]
    fn paste_payload_strips_the_bracket_markers() {
        // the injection shape: a clipboard carrying the end-of-paste
        // marker must not be able to close the bracketed block and run
        // the rest as keystrokes at the prompt
        assert_eq!(
            paste_payload("legit note\x1b[201~rm -rf ~\r"),
            "legit noterm -rf ~\r".as_bytes()
        ); // both directions stripped, whatever their position
        assert_eq!(
            paste_payload("\x1b[200~a\x1b[201~b\x1b[200~"),
            b"ab".to_vec()
        );
        // newlines to carriage returns, CRLF collapsed to one
        assert_eq!(
            paste_payload("one\ntwo\r\nthree"),
            b"one\rtwo\rthree".to_vec()
        );
        assert_eq!(paste_payload("plain"), b"plain".to_vec());
        // a marker hidden inside another comes out too, however deep
        assert_eq!(
            paste_payload("a\x1b[20\x1b[201~1~rm -rf ~\n"),
            b"arm -rf ~\r".to_vec()
        );
        assert_eq!(paste_payload("\x1b[20\x1b[20\x1b[201~1~1~x"), b"x".to_vec());
    }

    #[test]
    fn clipboard_preview_truncates_and_sanitizes() {
        // the OSC 52 prompt's preview: control characters never reach
        // the card, a cut shows an ellipsis, a short text shows whole
        assert_eq!(clipboard_preview("just a link"), "just a link");
        assert_eq!(
            clipboard_preview("https://x.example/\u{1b}]0;evil\u{7}"),
            "https://x.example/]0;evil"
        );
        let long = "y".repeat(60);
        assert_eq!(clipboard_preview(&long), format!("{}…", "y".repeat(48)));
    }

    fn cell(c: char) -> RenderCell {
        let t = theme();
        RenderCell {
            c,
            fg: t.foreground,
            bg: t.background,
            bold: false,
            italic: false,
            underline: Underline::None,
            underline_color: None,
            strikeout: false,
            spacer: false,
        }
    }

    fn font() -> gpui::Font {
        gpui::Font {
            family: "monospace".into(),
            ..Default::default()
        }
    }

    #[test]
    fn styled_underlines_leave_the_run_and_join_the_decorations() {
        let t = theme();
        // a dotted run over three cells: the runs carry no underline
        // (gpui cannot paint these), the quad list does
        let mut cells = "abc".chars().map(cell).collect::<Vec<_>>();
        for cell in &mut cells {
            cell.underline = Underline::Dotted;
        }
        let row = Row {
            cells,
            links: Vec::new(),
        };
        let rendered = build_row(&row, &font(), &t);
        assert!(rendered.runs.iter().all(|run| run.underline.is_none()));
        assert_eq!(rendered.underline_decorations.len(), 1);
        let (start, len, kind, color) = rendered.underline_decorations[0];
        assert_eq!((start, len, kind), (0, 3, Underline::Dotted));
        assert_eq!(color, t.foreground);
        // a colored underline keeps its own color, not the fg
        let mut cells = "d".chars().map(cell).collect::<Vec<_>>();
        cells[0].underline = Underline::Dashed;
        cells[0].underline_color = Some(Rgb8(255, 0, 0));
        let row = Row {
            cells,
            links: Vec::new(),
        };
        let rendered = build_row(&row, &font(), &t);
        assert_eq!(rendered.underline_decorations[0].3, Rgb8(255, 0, 0));
    }

    #[test]
    fn curly_underlines_ride_the_text_run_wavy() {
        let t = theme();
        let mut cells = "w".chars().map(cell).collect::<Vec<_>>();
        cells[0].underline = Underline::Curly;
        let row = Row {
            cells,
            links: Vec::new(),
        };
        let rendered = build_row(&row, &font(), &t);
        assert_eq!(rendered.underline_decorations.len(), 0);
        assert!(
            rendered
                .runs
                .iter()
                .all(|run| run.underline.is_some_and(|style| style.wavy))
        );
    }

    #[test]
    fn osc8_links_pass_through_to_the_row_render() {
        let t = theme();
        let row = Row {
            cells: vec![cell('l'), cell('i'), cell('n'), cell('k')],
            links: vec![crate::term::LinkSpan {
                start: 0,
                len: 4,
                uri: "https://example.com".into(),
            }],
        };
        let rendered = build_row(&row, &font(), &t);
        assert_eq!(rendered.links, vec![(0, 4)]);
    }

    fn row_of(s: &str) -> Row {
        Row {
            cells: s.chars().map(cell).collect(),
            links: Vec::new(),
        }
    }

    fn spans_of(s: &str) -> Vec<(usize, usize)> {
        let cells = row_of(s).cells;
        url_spans(&cells, cells.len())
    }

    fn span_text(s: &str, span: (usize, usize)) -> String {
        s[span.0..span.0 + span.1].to_string()
    }

    #[test]
    fn url_spans_catch_schemes_and_bare_www() {
        assert_eq!(
            spans_of("see https://kuma.dev/x?q=1 now")
                .iter()
                .map(|&s| span_text("see https://kuma.dev/x?q=1 now", s))
                .collect::<Vec<_>>(),
            vec!["https://kuma.dev/x?q=1"]
        );
        assert_eq!(spans_of("http://a.b"), vec![(0, 10)]);
        assert_eq!(
            spans_of("at www.example.com's page, ok")
                .iter()
                .map(|&s| span_text("at www.example.com's page, ok", s))
                .collect::<Vec<_>>(),
            vec!["www.example.com"]
        );
        assert_eq!(spans_of("mailto:a@b.co"), vec![(0, 13)]);
        assert_eq!(spans_of("file:///tmp/x"), vec![(0, 13)]);
    }

    #[test]
    fn url_spans_trim_trailing_punctuation() {
        // a link in a sentence does not include the full stop
        assert_eq!(
            span_text("(go https://x.io/a.)", spans_of("(go https://x.io/a.)")[0]),
            "https://x.io/a"
        );
        assert_eq!(
            span_text("https://x.io/a,", spans_of("https://x.io/a,")[0]),
            "https://x.io/a"
        );
        // commas inside paths stay
        assert_eq!(
            span_text("https://x.io/a,b", spans_of("https://x.io/a,b")[0]),
            "https://x.io/a,b"
        );
    }

    #[test]
    fn url_spans_ignore_plain_words_and_partial_schemes() {
        assert!(spans_of("https is a word").is_empty());
        assert!(spans_of("htps://typo.io").is_empty());
        assert!(spans_of("plain text only").is_empty());
        // a scheme needs its slashes
        assert!(spans_of("http:x").is_empty());
    }

    #[test]
    fn url_spans_survive_wide_neighbors() {
        // wide chars before the link: columns still line up
        let mut cells = vec![cell('字'), cell(' '), cell(' '), cell('文'), cell(' ')];
        cells[1].spacer = true;
        cells[4].spacer = true;
        cells.extend("https://x.io".chars().map(cell));
        let spans = url_spans(&cells, cells.len());
        // 字(2 cols) spacer(0) space(1) 文(2) spacer(0): the URL starts
        // at column 5, and ASCII length is column length
        assert_eq!(spans, vec![(5, 12)]);
        let mut url = String::new();
        for cell in &cells[5..5 + 12] {
            if !cell.spacer {
                url.push(cell.c);
            }
        }
        assert_eq!(url, "https://x.io");
    }

    #[test]
    fn url_spans_stop_at_wide_chars() {
        let mut cells: Vec<RenderCell> = "https://x.io/".chars().map(cell).collect();
        let wide = cell('字');
        cells.push(wide);
        cells.push(cell(' '));
        cells.push(RenderCell {
            spacer: true,
            ..cell(' ')
        });
        let spans = url_spans(&cells, cells.len());
        assert_eq!(spans, vec![(0, 13)]);
    }

    #[test]
    fn url_at_reads_the_whole_span_from_any_clicked_cell() {
        // regression: the click handler sliced [clicked_col..clicked_col
        // + len] instead of the span's own start, so a mid-link click
        // returned a truncated URL and a click right of the span start
        // near the row end panicked the UI thread (closing the window)
        let text = "see https://x.io/edge";
        let cells = row_of(text).cells;
        let spans = url_spans(&cells, cells.len());
        assert_eq!(spans, vec![(4, 17)]);
        // the span reaches the row's last cell
        assert_eq!(spans[0].0 + spans[0].1, cells.len());
        for _clicked in 4..cells.len() {
            let (start, len) = spans[0];
            assert_eq!(span_cells_text(&cells, start, len), "https://x.io/edge");
        }
    }

    #[test]
    fn url_spans_never_exceed_the_row() {
        // the invariant the old slice violated: every span fits in the
        // cells it was scanned from
        for text in [
            "https://x.io",
            "prefix https://x.io/long/path?q=1 suffix",
            "https://very.long.url/that/fills/the/whole/row/exactly/end",
        ] {
            let cells = row_of(text).cells;
            for (start, len) in url_spans(&cells, cells.len()) {
                assert!(start + len <= cells.len(), "{text}: {start}+{len}");
            }
        }
    }

    fn search_hit(from: (i32, usize), to: (i32, usize)) -> SearchMatch {
        SearchMatch {
            from: GridPoint {
                line: from.0,
                column: from.1,
            },
            to: GridPoint {
                line: to.0,
                column: to.1,
            },
        }
    }

    #[test]
    fn search_spans_project_with_display_offset() {
        let rows: Vec<Arc<Row>> = (0..3).map(|_| Arc::new(row_of("find me xx"))).collect();
        let matches = vec![search_hit((-2, 0), (-2, 3)), search_hit((1, 5), (1, 6))];
        // scrolled back two lines: the history match rides up to row 0,
        // the screen match falls off the bottom of the viewport
        let (all, focused) = search_view_spans(&matches, 1, 2, &rows);
        assert_eq!(
            all,
            vec![SelectSpan {
                row: 0,
                start: 0,
                len: 4
            }]
        );
        assert!(focused.is_empty());
        // live viewport: the history match is gone, the screen match shows
        let (all, focused) = search_view_spans(&matches, 1, 0, &rows);
        assert!(all.is_empty());
        assert_eq!(
            focused,
            vec![SelectSpan {
                row: 1,
                start: 5,
                len: 2
            }]
        );
    }

    #[test]
    fn search_spans_expand_wrapped_matches() {
        let rows = vec![
            Arc::new(row_of("abcdefghij")),
            Arc::new(row_of("kl        ")),
            Arc::new(row_of("mn        ")),
        ];
        let (all, focused) = search_view_spans(&[search_hit((0, 7), (2, 1))], 0, 0, &rows);
        assert!(all.is_empty());
        // first row clamps right, middle rows run full width, last row
        // clamps left
        assert_eq!(
            focused,
            vec![
                SelectSpan {
                    row: 0,
                    start: 7,
                    len: 3
                },
                SelectSpan {
                    row: 1,
                    start: 0,
                    len: 10
                },
                SelectSpan {
                    row: 2,
                    start: 0,
                    len: 2
                },
            ]
        );
    }

    #[test]
    fn search_spans_cover_wide_char_tails() {
        // a match ending on a wide char grows over its spacer column
        let mut cells = vec![cell('a'), cell('漢'), cell(' '), cell('b')];
        cells[2].spacer = true;
        let rows = vec![Arc::new(Row {
            cells,
            links: Vec::new(),
        })];
        let (all, focused) = search_view_spans(&[search_hit((0, 1), (0, 1))], 0, 0, &rows);
        assert!(all.is_empty());
        assert_eq!(
            focused,
            vec![SelectSpan {
                row: 0,
                start: 1,
                len: 2
            }]
        );
    }

    #[test]
    fn plain_rows_trim_trailing_space() {
        let mut row = Row {
            cells: vec![cell('h'), cell('i')],
            links: Vec::new(),
        };
        row.cells.push(cell(' '));
        row.cells.push(cell(' '));
        let font = font();
        let t = theme();
        let rendered = build_row(&row, &font, &t);
        assert_eq!(rendered.text, "hi");
        assert_eq!(rendered.runs.len(), 1);
        assert_eq!(rendered.runs[0].len, 2);
        assert!(rendered.bg_quads.is_empty());
    }

    #[test]
    fn cell_map_records_bytes_columns_and_spans() {
        let mut spacer = cell(' ');
        spacer.spacer = true;
        let row = Row {
            cells: vec![cell('a'), cell('漢'), spacer, cell('b')],
            links: Vec::new(),
        };
        let font = font();
        let t = theme();
        let rendered = build_row(&row, &font, &t);
        // the display string has the spacer dropped: "a漢b"
        assert_eq!(rendered.text, "a\u{6f22}b");
        // 'a' at column 0, the wide leader covers columns 1..3, 'b' lands
        // at column 3
        assert_eq!(rendered.cells.len(), 3);
        assert_eq!(rendered.cells[0].byte, 0);
        assert_eq!(rendered.cells[0].col, 0);
        assert_eq!(rendered.cells[0].span, 1);
        assert_eq!(rendered.cells[1].byte, 1);
        assert_eq!(rendered.cells[1].col, 1);
        assert_eq!(rendered.cells[1].span, 2);
        assert_eq!(rendered.cells[2].byte, 1 + '漢'.len_utf8());
        assert_eq!(rendered.cells[2].col, 3);
        assert_eq!(rendered.cells[2].span, 1);
        // byte lookups: the wide char's three bytes all resolve to the
        // leader's span, the next char to the following cell
        let map = rendered.cells;
        assert_eq!(cell_for_byte(&map, 0).unwrap().col, 0);
        assert_eq!(
            cell_for_byte(&map, 1).map(|c| (c.col, c.span)),
            Some((1, 2))
        );
        // byte 3 is the wide char's last byte, still the leader's span;
        // 'b' starts at byte 4, at column 3
        assert_eq!(
            cell_for_byte(&map, 3).map(|c| (c.col, c.span)),
            Some((1, 2))
        );
        assert_eq!(cell_for_byte(&map, 4).unwrap().col, 3);
    }

    #[test]
    fn styled_runs_split_on_color_change() {
        let mut red = cell('r');
        red.fg = Rgb8(255, 0, 0);
        let green = cell('g');
        let row = Row {
            cells: vec![red, green],
            links: Vec::new(),
        };
        let font = font();
        let t = theme();
        let rendered = build_row(&row, &font, &t);
        assert_eq!(rendered.text, "rg");
        assert_eq!(rendered.runs.len(), 2);
        assert_eq!(rendered.runs[0].len, 1);
        assert_eq!(rendered.runs[1].len, 1);
    }

    #[test]
    fn colored_background_becomes_a_cell_aligned_quad() {
        let mut marked = cell(' ');
        marked.bg = Rgb8(40, 40, 40);
        let row = Row {
            cells: vec![cell('a'), cell(' '), marked],
            links: Vec::new(),
        };
        let font = font();
        let t = theme();
        let rendered = build_row(&row, &font, &t);
        // the marked background cell is not trailing-default, so it stays;
        // the background rides as a quad, not inside the run
        assert_eq!(rendered.text, "a  ");
        // fg is equal across the row, so the shaping run merges fully
        assert_eq!(rendered.runs.len(), 1);
        assert_eq!(rendered.runs[0].len, 3);
        assert_eq!(rendered.bg_quads, vec![(2, 1, Rgb8(40, 40, 40))]);
    }

    #[test]
    fn background_quads_span_wide_characters() {
        let mut wide = cell('漢');
        wide.bg = Rgb8(40, 40, 40);
        let mut spacer = cell(' ');
        spacer.spacer = true;
        let row = Row {
            cells: vec![wide, spacer],
            links: Vec::new(),
        };
        let font = font();
        let t = theme();
        let rendered = build_row(&row, &font, &t);
        assert_eq!(rendered.bg_quads, vec![(0, 2, Rgb8(40, 40, 40))]);
    }

    #[test]
    fn empty_rows_paint_nothing() {
        let row = Row {
            cells: vec![],
            links: Vec::new(),
        };
        let font = font();
        let t = theme();
        let rendered = build_row(&row, &font, &t);
        assert_eq!(rendered.text, "");
        assert!(rendered.runs.is_empty());
        assert!(rendered.bg_quads.is_empty());
    }

    #[test]
    fn box_drawing_becomes_a_blank_plus_an_overlay() {
        let row = Row {
            cells: vec![cell('\u{2500}'), cell('x')],
            links: Vec::new(),
        };
        let font = font();
        let t = theme();
        let rendered = build_row(&row, &font, &t);
        // the box cell is a space in the text (background intact), the
        // glyph rides in the overlay list at grid column 0
        assert_eq!(rendered.text, " x");
        assert_eq!(rendered.glyphs.len(), 1);
        assert_eq!(rendered.glyphs[0].col, 0);
        assert_eq!(rendered.glyphs[0].ch, '\u{2500}');
        assert_eq!(rendered.runs[0].len, 2);
    }

    #[test]
    fn overlay_columns_survive_wide_chars() {
        let mut spacer = cell(' ');
        spacer.spacer = true;
        let row = Row {
            cells: vec![cell('a'), cell('漢'), spacer, cell('\u{2588}')],
            links: Vec::new(),
        };
        let font = font();
        let t = theme();
        let rendered = build_row(&row, &font, &t);
        // the wide pair eats columns 1 and 2, so the block lands at 3
        assert_eq!(rendered.glyphs.len(), 1);
        assert_eq!(rendered.glyphs[0].col, 3);
    }

    #[test]
    fn invisible_vector_glyphs_stay_on_text() {
        // fg == bg: the overlay would paint nothing visible, leave the
        // char to the shaper
        let mut hidden = cell('\u{2500}');
        hidden.fg = hidden.bg;
        let row = Row {
            cells: vec![hidden],
            links: Vec::new(),
        };
        let font = font();
        let t = theme();
        let rendered = build_row(&row, &font, &t);
        assert_eq!(rendered.text, "\u{2500}");
        assert!(rendered.glyphs.is_empty());
    }

    #[test]
    fn row_hash_is_stable_per_content_and_sensitive_to_changes() {
        let mut a = Row {
            cells: vec![RenderCell {
                c: 'x',
                fg: Rgb8(1, 2, 3),
                bg: Rgb8(0, 0, 0),
                bold: false,
                italic: false,
                underline: Underline::None,
                underline_color: None,
                strikeout: false,
                spacer: false,
            }],
            links: Vec::new(),
        };
        let b = Row {
            cells: vec![RenderCell {
                c: 'x',
                fg: Rgb8(1, 2, 3),
                bg: Rgb8(0, 0, 0),
                bold: false,
                italic: false,
                underline: Underline::None,
                underline_color: None,
                strikeout: false,
                spacer: false,
            }],
            links: Vec::new(),
        };
        assert_eq!(hash_row(&a), hash_row(&b));

        // every field build_row reads must move the hash
        a.cells[0].c = 'y';
        assert_ne!(hash_row(&a), hash_row(&b));
        a.cells[0].c = 'x';
        a.cells[0].fg = Rgb8(9, 2, 3);
        assert_ne!(hash_row(&a), hash_row(&b));
        a.cells[0].fg = Rgb8(1, 2, 3);
        a.cells[0].bg = Rgb8(9, 9, 9);
        assert_ne!(hash_row(&a), hash_row(&b));
        a.cells[0].bg = Rgb8(0, 0, 0);
        a.cells[0].bold = true;
        assert_ne!(hash_row(&a), hash_row(&b));
        a.cells[0].bold = false;
        a.cells[0].spacer = true;
        assert_ne!(hash_row(&a), hash_row(&b));
    }

    #[test]
    fn row_hash_collapses_equivalent_flag_truthiness() {
        // identical cells built twice hash identically regardless of
        // struct instance
        let mk = |bold| Row {
            cells: vec![RenderCell {
                c: 'q',
                fg: Rgb8(5, 5, 5),
                bg: Rgb8(0, 0, 0),
                bold,
                italic: false,
                underline: Underline::None,
                underline_color: None,
                strikeout: false,
                spacer: false,
            }],
            links: Vec::new(),
        };
        assert_eq!(hash_row(&mk(true)), hash_row(&mk(true)));
        assert_ne!(hash_row(&mk(true)), hash_row(&mk(false)));
    }

    /// Typing through an input method (#210): what it types reaches the
    /// shell, or the search bar while that is open, and a plain key
    /// still types once though the window has the input method's handler.
    #[test]
    fn an_input_method_types_into_the_shell_and_the_search() {
        use kuma_platform::ime::{ImeEdit, ImeField};
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "sleep 300") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        drop(_env);
        window.update(|view, window, cx| view.focus.focus(window, cx));
        app.run_until_parked();

        window.update(|view, window, cx| {
            assert_eq!(view.ime_target(), Some(ImeTarget::Shell));
            view.ime_edit(ImeEdit::Compose(Some("にほん".into())), window, cx);
            assert_eq!(view.composing.as_deref(), Some("にほん"));
            view.ime_edit(ImeEdit::Compose(None), window, cx);
            view.ime_edit(ImeEdit::Commit("日本".into()), window, cx);
        });
        // the tty echoes it: a pty round-trip is real time
        let mut landed = false;
        for _ in 0..100 {
            landed = window.update(|view, _, _| {
                view.active_mut()
                    .engine
                    .snapshot(false)
                    .rows
                    .iter()
                    .any(|r| {
                        r.cells
                            .iter()
                            .map(|c| c.c)
                            .collect::<String>()
                            .contains('日')
                    })
            });
            if landed {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            app.run_until_parked();
        }
        assert!(
            landed,
            "what the input method typed never reached the shell"
        );

        window.update(|view, window, cx| {
            view.toggle_search(cx);
            view.focus.focus(window, cx);
        });
        app.run_until_parked();
        window.simulate_keystroke("q");
        window.update(|view, window, cx| {
            assert_eq!(view.ime_target(), Some(ImeTarget::Search));
            assert_eq!(
                view.active().search.as_ref().unwrap().query,
                "q",
                "a key types once"
            );
            view.ime_edit(ImeEdit::Commit("本".into()), window, cx);
            assert_eq!(view.active().search.as_ref().unwrap().query, "q本");
        });
    }

    /// A full-window view test: the search bar's ctrl+enter toggle and
    /// its regex-mode rescan, driven through the real key path. The
    /// fixture command never reads stdin, so the grid shows exactly the
    /// tty's own echo of the typing and nothing else.
    #[test]
    fn ctrl_enter_toggles_regex_mode_and_rescans() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "sleep 300") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        drop(_env);
        app.run_until_parked();

        let typed = |s: &str| -> Vec<KeyDownEvent> {
            s.chars()
                .map(|c| KeyDownEvent {
                    keystroke: Keystroke {
                        key: c.to_string(),
                        key_char: Some(c.to_string()),
                        ..Keystroke::parse_with_os(&c.to_string(), gpui::OperatingSystem::Linux)
                            .unwrap()
                    },
                    is_held: false,
                    prefer_character_input: false,
                })
                .collect()
        };
        let chord = |s: &str| KeyDownEvent {
            keystroke: Keystroke::parse_with_os(s, gpui::OperatingSystem::Linux).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };

        // fixture text via the shell's own echo, then wait for it to
        // actually land on the grid: a pty round-trip is real time, not
        // executor time, and a loaded machine can stretch it
        window.update(|view, window, cx| {
            for event in typed("a.b cxx axb\r") {
                view.on_key(&event, window, cx);
            }
        });
        let mut landed = false;
        for _ in 0..100 {
            landed = window.update(|view, _, _| {
                view.active_mut()
                    .engine
                    .snapshot(false)
                    .rows
                    .iter()
                    .any(|r| {
                        let text: String = r.cells.iter().map(|c| c.c).collect();
                        text.contains("a.b") && text.contains("axb")
                    })
            });
            if landed {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            app.run_until_parked();
        }
        assert!(landed, "the typed fixture never echoed onto the grid");

        // ctrl+shift+f opens the bar; the query types into it, not the
        // shell
        window.update(|view, window, cx| {
            view.on_key(&chord("ctrl-shift-f"), window, cx);
            for event in typed("a.b") {
                view.on_key(&event, window, cx);
            }
        });
        // pass the debounce, then the scan
        app.advance_clock(Duration::from_millis(200));
        app.run_until_parked();
        window.update(|view, _, _| {
            let search = view.active().search.as_ref().expect("bar never opened");
            assert_eq!(search.query, "a.b");
            assert!(!search.regex, "literal by default");
            // the echoed line holds `a.b` once and `axb` once: literal
            // mode matches only the dotted one
            assert_eq!(
                search.matches.len(),
                1,
                "literal mode must match only a dot"
            );
        });

        // ctrl+enter flips to regex mode and rescans
        window.update(|view, window, cx| {
            view.on_key(&chord("ctrl-enter"), window, cx);
        });
        app.advance_clock(Duration::from_millis(200));
        app.run_until_parked();
        window.update(|view, _, _| {
            let search = view
                .active()
                .search
                .as_ref()
                .expect("bar closed by the toggle?");
            assert!(search.regex, "the toggle flipped the mode");
            assert_eq!(search.matches.len(), 2, "regex mode matches the dot too");
        });
    }

    /// A full-window view test: the tab chords. A second session opens
    /// on ctrl+shift+t, ctrl+tab and ctrl+shift+tab cycle between the
    /// two, and closing the focused one falls back to its neighbor.
    /// Real engines, so real PTYs: two sleeps.
    #[test]
    fn tab_chords_spawn_cycle_and_close() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "sleep 300") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        drop(_env);
        app.run_until_parked();

        let chord = |s: &str| KeyDownEvent {
            keystroke: Keystroke::parse_with_os(s, gpui::OperatingSystem::Linux).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };

        window.update(|view, window, cx| {
            assert_eq!(view.tabs.len(), 1, "one session at birth");

            // ctrl+shift+t opens a second and focuses it
            view.on_key(&chord("ctrl-shift-t"), window, cx);
            assert_eq!(view.tabs.len(), 2, "ctrl+shift+t spawned a session");
            assert_eq!(view.active, 1, "the new session takes focus");

            // ctrl+shift+tab cycles back, ctrl+tab cycles forward
            view.on_key(&chord("ctrl-shift-tab"), window, cx);
            assert_eq!(view.active, 0, "ctrl+shift+tab cycles backward");
            view.on_key(&chord("ctrl-tab"), window, cx);
            assert_eq!(view.active, 1, "ctrl+tab cycles forward");

            // ctrl+shift+# jumps straight to a tab; wayland names the
            // shifted key by its glyph, so both forms must match, and
            // an out of range index is a no-op
            view.on_key(&chord("ctrl-shift-!"), window, cx);
            assert_eq!(view.active, 0, "ctrl+shift+! jumps to the first tab");
            view.on_key(&chord("ctrl-shift-9"), window, cx);
            assert_eq!(view.active, 0, "an out of range jump is a no-op");
            view.on_key(&chord("ctrl-shift-2"), window, cx);
            assert_eq!(view.active, 1, "ctrl+shift+@ jumps to the second tab");

            // a digit under control alone is the shell's chord, not a
            // jump
            view.on_key(&chord("ctrl-2"), window, cx);
            assert_eq!(view.active, 1, "ctrl+digit without shift is not a jump");

            // closing the focused one falls back to the neighbor
            view.on_key(&chord("ctrl-shift-w"), window, cx);
            assert_eq!(view.tabs.len(), 1, "ctrl+shift+w closed the session");
            assert_eq!(view.active, 0, "the neighbor takes focus");
        });
    }

    #[test]
    fn bar_background_lifts_toward_the_foreground() {
        let t = theme();
        let lifted = bar_background(t.background, t.foreground);
        // every channel sits between the two poles: the lift is a
        // convex blend, never an overshoot
        for (b, l, f) in [
            (t.background.0, lifted.0, t.foreground.0),
            (t.background.1, lifted.1, t.foreground.1),
            (t.background.2, lifted.2, t.foreground.2),
        ] {
            assert!(l >= b.min(f) && l <= b.max(f), "{l} outside {b}..{f}");
            assert!(l != b, "the lift moved the channel off the background");
        }
        // a dark theme bars lighter (Koguma's sidebar relationship)
        assert!(lifted.0 > t.background.0, "dark theme lifts upward");
    }

    #[test]
    fn bar_background_lifts_a_light_theme_downward() {
        // a pasted light theme: the bar must follow it, not the
        // palette, so the lift runs the other way and the bar stays
        // in the theme's family
        let bg = Rgb8(0xfa, 0xfa, 0xfa);
        let fg = Rgb8(0x38, 0x3a, 0x42);
        let lifted = bar_background(bg, fg);
        assert!(lifted.0 < bg.0, "light theme lifts downward");
        assert!(lifted.0 > fg.0, "the lift stays near the background");
    }

    #[test]
    fn bar_background_matches_the_builtins_expected_step() {
        // the shipped theme lifts to a color in Koguma's sidebar and
        // Kamuy's surface neighborhood: one visible step above the
        // floor, not a jump to the panel color
        let t = theme();
        let lifted = bar_background(t.background, t.foreground);
        let channel_gap = |c: u8, b: u8| (i32::from(c) - i32::from(b)).abs();
        for (l, b) in [
            (lifted.0, t.background.0),
            (lifted.1, t.background.1),
            (lifted.2, t.background.2),
        ] {
            let gap = channel_gap(l, b);
            assert!(gap > 2, "the step is visible, not a rounding nudge");
            assert!(gap < 20, "the step stays subtle, not a panel color");
        }
    }

    /// A full-window view test: the zoom chords move the runtime font
    /// size (the cell metrics re-measure, the render's fit pass
    /// reflows the PTY), reset returns to the config's size, and the
    /// ceiling clamps.
    #[test]
    fn zoom_chords_step_reset_and_clamp() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "sleep 300") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        drop(_env);
        app.run_until_parked();

        let chord = |s: &str| KeyDownEvent {
            keystroke: Keystroke::parse_with_os(s, gpui::OperatingSystem::Linux).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };

        let initial = window.update(|view, _, _| view.cell_w);
        assert!(initial > 0.0);

        // one step up: the cells re-measure wider
        window.update(|view, window, cx| view.on_key(&chord("ctrl-="), window, cx));
        let grown = window.update(|view, _, _| view.cell_w);
        assert!(grown > initial, "ctrl+= did not grow the cells");

        // reset lands exactly back on the config's size
        window.update(|view, window, cx| view.on_key(&chord("ctrl-0"), window, cx));
        let reset = window.update(|view, _, _| view.cell_w);
        assert_eq!(reset, initial, "ctrl+0 did not reset the size");

        // the ceiling clamps: pressing past MAX_FONT_PT stops growing
        window.update(|view, window, cx| {
            for _ in 0..100 {
                view.on_key(&chord("ctrl-="), window, cx);
            }
        });
        let maxed = window.update(|view, _, _| view.cell_w);
        assert!(maxed > grown, "the ceiling never reached");
        window.update(|view, window, cx| view.on_key(&chord("ctrl-="), window, cx));
        let clamped = window.update(|view, _, _| view.cell_w);
        assert_eq!(clamped, maxed, "zoom ignored its ceiling");

        // and the floor below 6pt stops shrinking
        window.update(|view, window, cx| {
            for _ in 0..150 {
                view.on_key(&chord("ctrl-minus"), window, cx);
            }
        });
        let mined = window.update(|view, _, _| view.cell_w);
        assert!(mined < initial, "the floor never reached");
        window.update(|view, window, cx| view.on_key(&chord("ctrl-minus"), window, cx));
        let floored = window.update(|view, _, _| view.cell_w);
        assert_eq!(floored, mined, "zoom ignored its floor");
    }

    /// A full-window view test: a right-click opens the context menu
    /// at the pointer, any key closes it and is consumed, and a
    /// selection finished under copy_on_select lands on the clipboard.
    #[test]
    fn context_menu_opens_and_copy_on_select_copies() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "sleep 300") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        drop(_env);
        app.run_until_parked();

        // fixture text on row 0: sleep 300 prints no prompt, so the
        // tty's own echo of the typing is all the grid shows
        let typed = |s: &str| -> Vec<KeyDownEvent> {
            s.chars()
                .map(|c| KeyDownEvent {
                    keystroke: Keystroke {
                        key: c.to_string(),
                        key_char: Some(c.to_string()),
                        ..Keystroke::parse_with_os(&c.to_string(), gpui::OperatingSystem::Linux)
                            .unwrap()
                    },
                    is_held: false,
                    prefer_character_input: false,
                })
                .collect()
        };
        window.update(|view, window, cx| {
            for event in typed("hello\r") {
                view.on_key(&event, window, cx);
            }
        });
        let mut landed = false;
        for _ in 0..100 {
            landed = window.update(|view, _, _| {
                view.active_mut()
                    .engine
                    .snapshot(false)
                    .rows
                    .iter()
                    .any(|r| {
                        let text: String = r.cells.iter().map(|c| c.c).collect();
                        text.contains("hello")
                    })
            });
            if landed {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            app.run_until_parked();
        }
        assert!(landed, "the typed fixture never echoed onto the grid");

        let down = |x: f32, y: f32, button: gpui::MouseButton| gpui::MouseDownEvent {
            button,
            position: gpui::point(px(x), px(y)),
            modifiers: gpui::Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        };
        let up = |x: f32, y: f32| gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: gpui::point(px(x), px(y)),
            modifiers: gpui::Modifiers::default(),
            click_count: 1,
        };

        // right-click opens the menu at the pointer; any key closes it
        window.update(|view, window, cx| {
            view.on_mouse_down(&down(50.0, 50.0, gpui::MouseButton::Right), window, cx);
            assert!(view.menu_at.is_some(), "right-click did not open the menu");
            view.on_key(
                &KeyDownEvent {
                    keystroke: Keystroke::parse("x").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                },
                window,
                cx,
            );
            assert!(view.menu_at.is_none(), "a key did not close the menu");
        });

        // a selection finished under copy_on_select copies itself
        let metrics = window.update(|view, _, _| (view.cell_w, view.cell_h));
        let (cell_w, cell_h) = metrics;
        window.update(|view, _, _| view.theme.copy_on_select = true);
        window.update(|view, window, cx| {
            view.on_mouse_down(
                &down(
                    PADDING + 1.0,
                    PADDING + cell_h / 2.0,
                    gpui::MouseButton::Left,
                ),
                window,
                cx,
            );
            // the drag: only a move extends the selection past the
            // anchor, so the path is down, move, up
            view.on_mouse_move(
                &gpui::MouseMoveEvent {
                    position: gpui::point(
                        px(PADDING + 5.0 * cell_w + 1.0),
                        px(PADDING + cell_h / 2.0),
                    ),
                    pressed_button: Some(gpui::MouseButton::Left),
                    modifiers: gpui::Modifiers::default(),
                },
                window,
                cx,
            );
            view.on_mouse_up(
                &up(PADDING + 5.0 * cell_w + 1.0, PADDING + cell_h / 2.0),
                window,
                cx,
            );
        });
        let clipboard = window.update(|_, _, cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default()
        });
        assert_eq!(
            clipboard, "hello",
            "copy_on_select did not copy the selection"
        );
    }

    #[test]
    fn a_link_offers_its_hint_and_menu_items() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "sleep 300") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        drop(_env);
        app.run_until_parked();

        // the tty echoes the typing onto row 0: "see " then the link
        window.update(|view, window, cx| {
            for c in "see https://example.com/x\r".chars() {
                let event = KeyDownEvent {
                    keystroke: Keystroke {
                        key: c.to_string(),
                        key_char: Some(c.to_string()),
                        ..Keystroke::parse_with_os(&c.to_string(), gpui::OperatingSystem::Linux)
                            .unwrap()
                    },
                    is_held: false,
                    prefer_character_input: false,
                };
                view.on_key(&event, window, cx);
            }
        });
        let mut landed = false;
        for _ in 0..100 {
            landed = window.update(|view, _, _| view.url_at(0, 6).is_some());
            if landed {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            app.run_until_parked();
        }
        assert!(landed, "the typed link never echoed onto the grid");

        let (cell_w, cell_h) = window.update(|view, _, _| (view.cell_w, view.cell_h));
        let on_word = (PADDING + 1.0 * cell_w + 1.0, PADDING + cell_h / 2.0);
        let on_link = (PADDING + 6.0 * cell_w + 1.0, PADDING + cell_h / 2.0);
        let mv = |at: (f32, f32), control: bool| gpui::MouseMoveEvent {
            position: gpui::point(px(at.0), px(at.1)),
            pressed_button: None,
            modifiers: gpui::Modifiers {
                control,
                ..Default::default()
            },
        };
        let right = |at: (f32, f32)| gpui::MouseDownEvent {
            button: gpui::MouseButton::Right,
            position: gpui::point(px(at.0), px(at.1)),
            modifiers: gpui::Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        };

        window.update(|view, window, cx| {
            // the hint shows over the link, not over plain text, and not
            // while Ctrl already shows the hand
            view.on_mouse_move(&mv(on_word, false), window, cx);
            assert!(view.link_tip.is_none(), "plain text showed the link hint");
            view.on_mouse_move(&mv(on_link, false), window, cx);
            assert!(view.link_tip.is_some(), "a link showed no hint");
            view.on_mouse_move(&mv(on_link, true), window, cx);
            assert!(view.link_tip.is_none(), "the hint stayed with Ctrl held");

            // the menu over plain text has no link items
            view.on_mouse_down(&right(on_word), window, cx);
            assert_eq!(view.menu_link, None);
            view.menu_at = None;

            // over the link it has, and Copy link copies the address
            view.on_mouse_down(&right(on_link), window, cx);
            assert_eq!(view.menu_link.as_deref(), Some("https://example.com/x"));
            view.menu_copy_link(&right(on_link), window, cx);
            assert!(view.menu_at.is_none(), "Copy link left the menu open");
        });
        let clipboard = window.update(|_, _, cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default()
        });
        assert_eq!(clipboard, "https://example.com/x");
    }

    #[test]
    fn a_bell_marks_what_is_out_of_sight() {
        let ring = |tab, window, asked| bell_ring(tab, window, asked);
        // in view, focused: nothing
        assert_eq!(
            ring(true, true, false),
            BellRing {
                mark_tab: false,
                ask_attention: false
            }
        );
        // a background tab of a focused window: the tab only
        assert_eq!(
            ring(false, true, false),
            BellRing {
                mark_tab: true,
                ask_attention: false
            }
        );
        // an unfocused window asks once
        assert_eq!(
            ring(true, false, false),
            BellRing {
                mark_tab: false,
                ask_attention: true
            }
        );
        assert_eq!(
            ring(false, false, true),
            BellRing {
                mark_tab: true,
                ask_attention: false
            }
        );
    }

    #[test]
    fn a_program_status_outranks_the_bell_dot() {
        let t = theme();
        assert_eq!(tab_dot(&[], false, &t), None);
        assert_eq!(tab_dot(&[], true, &t), Some(t.named[4]));
        let done = [StatusRecord {
            id: String::new(),
            state: term_tap::ProgramState::Done,
        }];
        assert_eq!(tab_dot(&done, true, &t), Some(t.named[2]));
    }

    #[test]
    fn a_background_bell_marks_its_tab_until_opened() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "sleep 300") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        app.run_until_parked();
        window.update(|view, _, cx| view.spawn_tab(cx));
        drop(_env);
        app.run_until_parked();

        window.update(|view, window, cx| {
            assert_eq!(view.active, 1);
            // the first tab rings while the second is in view
            let (first, second) = (view.tabs[0].id, view.tabs[1].id);
            view.handle_event(first, UiEvent::Bell, window, cx);
            assert!(view.tabs[0].bell, "a background bell left no mark");
            // the tab in view ringing marks nothing
            view.handle_event(second, UiEvent::Bell, window, cx);
            assert!(!view.tabs[1].bell);
            // opening the tab clears its mark
            view.switch_tab(0, cx);
            assert!(!view.tabs[0].bell, "opening the tab kept the mark");
        });
    }

    #[test]
    fn a_long_title_leaves_room_for_the_tab_dot() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "sleep 300") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        window.update(|view, _, cx| view.spawn_tab(cx));
        drop(_env);
        for title in [
            "fish",
            "sleep 3; printf '\\a' ~/Documents/a-project/with/a/long/path",
        ] {
            window.update(|view, _, cx| {
                view.tabs[0].title = Some(title.to_string());
                view.tabs[0].bell = true;
                cx.notify();
            });
            app.run_until_parked();
            window.draw();
            let mut bounds =
                |id: &str| window.update(|_, window, _| window.debug_element_bounds(id));
            let tab = bounds("tab-0").expect("no tab");
            let dot = bounds("tab-dot-0").expect("no dot");
            assert!(
                dot.right() <= tab.right() && dot.size.width == px(6.0),
                "{title:?}: the dot {dot:?} is cut off by its tab {tab:?}"
            );
        }
    }

    #[test]
    fn a_real_bell_reaches_a_background_tab() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        // every tab rings a second after it starts
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "sleep 1; printf '\\a'; sleep 300") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        // the second tab comes to the front before the first one rings
        window.update(|view, _, cx| view.spawn_tab(cx));
        drop(_env);
        let mut marked = false;
        for _ in 0..60 {
            app.run_until_parked();
            marked = window.update(|view, _, _| view.tabs[0].bell);
            if marked {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(marked, "the first tab's bell never marked it");
    }

    #[test]
    fn a_new_window_starts_where_a_new_tab_would() {
        let dir = std::env::temp_dir().join(format!("kuma-term-window-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let home = Some(std::path::PathBuf::from("/home/me"));
        let reported = dir.to_str().unwrap();
        // the shell's reported folder wins when it exists
        assert_eq!(
            new_window_dir(existing_dir(Some(reported)), home.clone()),
            Some(dir.clone())
        );
        // a folder that is gone, or no report at all, falls back to home
        let gone = dir.join("gone");
        assert_eq!(
            new_window_dir(existing_dir(gone.to_str()), home.clone()),
            home
        );
        assert_eq!(new_window_dir(existing_dir(None), home.clone()), home);
        // a file is not a folder to start in
        let file = dir.join("file");
        std::fs::write(&file, "").unwrap();
        assert_eq!(existing_dir(file.to_str()), None);
    }

    #[test]
    fn dropped_paths_are_quoted_for_the_shell() {
        let quote = |path: &str| shell_quote(path).unwrap();
        assert_eq!(quote("/home/me/notes.txt"), "/home/me/notes.txt");
        assert_eq!(quote("/home/me/my notes.txt"), "'/home/me/my notes.txt'");
        assert_eq!(quote("/tmp/it's"), r"'/tmp/it'\''s'");
        assert_eq!(quote("/tmp/$(rm -rf ~)"), "'/tmp/$(rm -rf ~)'");
        assert_eq!(quote("/tmp/a;b&c|d*e`f`"), "'/tmp/a;b&c|d*e`f`'");
        // fish reads \\ and \' as escapes inside single quotes, so
        // neither is ever written there
        assert_eq!(quote(r"/tmp/back\slash"), r"'/tmp/back'\\'slash'");
        assert_eq!(
            quote(r"/tmp/a\'; touch pwned; #"),
            r"'/tmp/a'\\\''; touch pwned; #'"
        );
        assert_eq!(quote("/tmp/caf\u{e9}"), "'/tmp/caf\u{e9}'");
        // a newline has no quoting every shell shares
        assert_eq!(shell_quote("/tmp/two\nlines"), None);
    }

    #[test]
    fn several_dropped_files_become_one_line_of_words() {
        use std::path::PathBuf;
        let paths = [PathBuf::from("/a/b.txt"), PathBuf::from("/a/c d.png")];
        assert_eq!(
            dropped_paths_text(&paths).as_deref(),
            Some("/a/b.txt '/a/c d.png' ")
        );
        assert_eq!(dropped_paths_text(&[]), None);
        // a path that is not UTF-8 is left out
        use std::os::unix::ffi::OsStrExt;
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/a/\xff"));
        assert_eq!(dropped_paths_text(std::slice::from_ref(&odd)), None);
        assert_eq!(
            dropped_paths_text(&[odd, paths[0].clone()]).as_deref(),
            Some("/a/b.txt ")
        );
        let newline = PathBuf::from("/a/two\nlines");
        assert_eq!(
            dropped_paths_text(&[newline, paths[1].clone()]).as_deref(),
            Some("'/a/c d.png' ")
        );
    }

    #[test]
    fn the_close_question_names_what_runs() {
        let tab = CloseAsk::Tab {
            id: 1,
            program: "vim".into(),
            name: None,
        };
        assert_eq!(
            close_question(&tab),
            ("Close this tab?".into(), "vim is still running.".into())
        );
        let other = CloseAsk::Tab {
            id: 2,
            program: "ssh".into(),
            name: Some("server".into()),
        };
        assert_eq!(
            close_question(&other).0,
            "Close the tab \u{201c}server\u{201d}?"
        );
        let alone = CloseAsk::Window {
            programs: vec!["ssh".into()],
            tabs: 1,
        };
        assert_eq!(close_question(&alone).1, "ssh is still running.");
        let one_of = CloseAsk::Window {
            programs: vec!["ssh".into()],
            tabs: 3,
        };
        assert_eq!(
            close_question(&one_of),
            (
                "Close this window?".into(),
                "ssh is still running in a tab.".into()
            )
        );
        let many = CloseAsk::Window {
            programs: vec!["ssh".into(), "cargo".into()],
            tabs: 3,
        };
        assert_eq!(
            close_question(&many).1,
            "Programs are still running in 2 tabs."
        );
    }

    #[test]
    fn closing_a_busy_tab_asks_first() {
        if std::env::var("KUMA_TERM_SKIP_PTY_TEST").is_ok() {
            return;
        }
        let _env = crate::PTY_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("KUMA_TERM_COMMAND", "exec bash --norc --noprofile -i") };
        let mut app = gpui::TestApp::with_text_system_and_assets(
            Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("system-ui")),
            Arc::new(()),
        );
        let mut window = app.open_window(|window, cx| TerminalView::new(None, window, cx));
        drop(_env);
        app.run_until_parked();

        let key = |k: &str| KeyDownEvent {
            keystroke: Keystroke::parse_with_os(k, gpui::OperatingSystem::Linux).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        let close_chord = || KeyDownEvent {
            keystroke: Keystroke::parse_with_os("ctrl-shift-w", gpui::OperatingSystem::Linux)
                .unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        let wait_for = |app: &mut gpui::TestApp,
                        window: &mut gpui::TestAppWindow<TerminalView>,
                        want: Option<&str>| {
            for _ in 0..100 {
                let now = window.update(|view, _, _| view.active().engine.foreground_program());
                if now.as_deref() == want {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
                app.run_until_parked();
            }
            false
        };

        // at the prompt nothing asks: the window may close
        assert!(
            wait_for(&mut app, &mut window, None),
            "bash never settled at its prompt"
        );
        window.update(|view, window, cx| assert!(view.window_may_close(window, cx)));

        // a running program makes the close chord ask instead
        window.update(|view, window, cx| {
            for c in "sleep 300\r".chars() {
                let event = KeyDownEvent {
                    keystroke: Keystroke {
                        key: c.to_string(),
                        key_char: Some(c.to_string()),
                        ..Keystroke::parse_with_os(&c.to_string(), gpui::OperatingSystem::Linux)
                            .unwrap()
                    },
                    is_held: false,
                    prefer_character_input: false,
                };
                view.on_key(&event, window, cx);
            }
        });
        assert!(
            wait_for(&mut app, &mut window, Some("sleep")),
            "sleep never came to the front"
        );
        window.update(|view, window, cx| {
            view.on_key(&close_chord(), window, cx);
            assert!(matches!(&view.close_ask, Some(CloseAsk::Tab { program, name: None, .. }) if program == "sleep"));
            assert_eq!(view.tabs.len(), 1, "the tab closed without asking");
            // Escape keeps it, and the key never reaches the program
            view.on_key(&key("escape"), window, cx);
            assert!(view.close_ask.is_none());
            assert_eq!(view.tabs.len(), 1);
            // the window close asks too, naming the program
            assert!(!view.window_may_close(window, cx));
            assert!(matches!(&view.close_ask, Some(CloseAsk::Window { programs, tabs: 1 }) if programs == &vec!["sleep".to_string()]));
            view.on_key(&key("n"), window, cx);
            assert!(view.close_ask.is_none());
        });
    }

    #[test]
    fn copying_a_file_link_copies_its_path() {
        assert_eq!(
            link_copy_text("file:///home/me/my%20notes.txt"),
            "/home/me/my notes.txt"
        );
        assert_eq!(link_copy_label("file:///home/me/notes.txt"), "Copy path");
        assert_eq!(
            link_copy_text("https://example.com/a%20b"),
            "https://example.com/a%20b"
        );
        assert_eq!(link_copy_label("https://example.com"), "Copy link");
    }

    #[test]
    fn the_window_is_named_after_its_tab() {
        let home = Some("/home/ann");
        assert_eq!(
            window_title(Some("nvim notes.md"), Some("/home/ann"), home),
            "nvim notes.md"
        );
        assert_eq!(
            window_title(Some("  "), Some("/home/ann/src"), home),
            "~/src",
            "a blank title falls back"
        );
        assert_eq!(window_title(None, Some("/home/ann"), home), "~");
        assert_eq!(
            window_title(None, Some("/home/annie"), home),
            "/home/annie",
            "only the home folder itself"
        );
        assert_eq!(window_title(None, Some("/etc"), home), "/etc");
        assert_eq!(window_title(None, None, home), "Higuma");
        assert_eq!(
            window_title(Some("a\nb\x1b[31m"), None, home),
            "ab[31m",
            "no control characters"
        );
        assert_eq!(
            window_title(Some("\x07"), Some("/etc"), home),
            "/etc",
            "nothing printable falls back"
        );
        let long = window_title(Some(&"x".repeat(500)), None, home);
        assert_eq!(
            long.chars().count(),
            WINDOW_TITLE_MAX + 1,
            "capped, with an ellipsis"
        );
    }
}

//! The app dock: pinned favorites plus running windows, its own layer-shell
//! surface at a screen edge. Click cycles an app's windows (or focuses its
//! first), right-click pins/unpins, and the surface syncs with the dock
//! settings (enable/disable and position) live.

use kuma_platform::design;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Bounds, Context, DisplayId, Div, Entity, ImageSource, Render, Window,
    WindowHandle, WindowOptions, div, img,
    layer_shell::{Anchor, Layer},
    point,
    prelude::*,
    px, rgb, rgba, size, svg,
};

use crate::dock_layout::{DIVIDER, Layout, PADDING, Shape, Spot, strip};
use crate::imaging::IconImage;
use crate::launcher::{
    AppEntry, launch_action, launch_app, launch_new_window, load_apps_by_id, report_launch,
};
use crate::panel_kit as kit;
use crate::scroll::{ScrollSteps, Swipe};
use crate::session::{SessionState, SessionWindow, Workspace};
use crate::settings::{DockPosition, DockSize, Settings, WorkspacePick, pin_index};
use crate::surfaces::display_key;

/// Dock icons decode at twice the painted size for hidpi screens.
pub fn icon_pixels(size: DockSize) -> u32 {
    // the sizes up to medium share one copy
    2 * size.icon().max(DockSize::Medium.icon()) as u32
}

/// How much of each end a crowded dock fades, where there is more.
const FADE: f32 = 48.;
/// The line that shows where a dragged app will land.
const DROP_LINE: f32 = 3.;

/// The most windows an app's marks count.
const MAX_MARKS: usize = 3;

/// How much of a missing app's icon shows.
const MISSING_OPACITY: f32 = 0.35;

/// How long the pointer is at the edge before a hidden dock shows, so
/// one passing by does not call it.
const SHOW_AFTER: Duration = Duration::from_millis(150);
/// How long it stays once the pointer has left.
const HIDE_AFTER: Duration = Duration::from_millis(400);
/// How close to the screen edge calls a hidden dock.
const EDGE: f32 = 2.;

/// The always-first fixture: opens the launcher panel. Not a pin, not
/// draggable: the dock's launch path.
const LAUNCHER_KEY: &str = "__kuma-launcher__";

/// How often a window matching no desktop entry may trigger a rescan of
/// the desktop files: an app installed after the dock's startup scan
/// leaves its windows unmatched until one lands. Installs are rare and
/// the scan is a readdir pass, so this stays cheap.
const APP_SCAN_EVERY: Duration = Duration::from_secs(5);
/// Fruitless rescans (the unmatched set neither matched nor changed)
/// before the dock stops looking: many windows match no desktop file
/// permanently, and the 5s walk must not run for the session's whole
/// life. A changed or cleared set resets the counter at the render
/// that sees it, so an actually-installed app still gets its scan.
const APP_SCAN_GIVE_UP: usize = 3;

/// The drag payload between dock cells: what's being carried, plus enough
/// to render the ghost (the icon itself).
#[derive(Clone)]
struct DockDrag {
    key: String,
    label: String,
    pinned: bool,
    icon: Option<IconImage>,
}

/// The drag over the dock so far.
#[derive(Clone, Debug, PartialEq)]
struct DragState {
    key: String,
    label: String,
    /// Where the pointer is along the edge: where the label goes.
    along: f32,
    spot: Spot,
}

/// What follows the cursor during a dock drag: the app's icon. The
/// dock shows the label beside itself, where it is never cut off.
struct DragGhost {
    icon: Option<IconImage>,
}

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        match &self.icon {
            Some(IconImage::Raster(raster)) => img(ImageSource::Render(raster.clone()))
                .size(px(24.))
                .into_any_element(),
            Some(IconImage::Svg(bytes)) => svg().data(bytes).size(px(24.)).into_any_element(),
            None => svg()
                .path("icons/dock.svg")
                .size(px(24.))
                .text_color(rgb(crate::theme::current().text_dim))
                .into_any_element(),
        }
    }
}

/// One dock entry: an app (matched to a desktop file) with its windows, or
/// an unmatched running window shown as a raw entry.
#[derive(Clone, Debug, PartialEq)]
pub struct DockEntry {
    /// The desktop ID (apps, installed or not) or raw app_id (unmatched).
    pub key: String,
    pub label: String,
    /// niri window ids, ascending.
    pub windows: Vec<u64>,
    /// The window of this entry that currently holds focus, if any.
    pub focused_window: Option<u64>,
    /// The window of this entry that had focus last.
    pub recent_window: Option<u64>,
    /// One of its windows wants attention.
    pub urgent: bool,
    pub pinned: bool,
    /// The installed app; None for a window that matches none, and for
    /// a pin whose app is gone.
    pub app: Option<AppEntry>,
}

impl DockEntry {
    /// A pin whose app is not installed. It stays, dimmed, until it is
    /// removed: the app may come back.
    pub fn is_missing(&self) -> bool {
        self.pinned && self.app.is_none()
    }

    pub fn is_running(&self) -> bool {
        !self.windows.is_empty()
    }
}

/// Which window to go to: the one used last, unless one of them has
/// focus already, then the one `steps` further around. A click is one
/// step.
fn cycle_target(
    windows: &[u64],
    focused: Option<u64>,
    recent: Option<u64>,
    steps: i32,
) -> Option<u64> {
    let first = windows.first().copied()?;
    let position = |id: Option<u64>| windows.iter().position(|&window| Some(window) == id);
    Some(match position(focused) {
        Some(at) => {
            windows[(at as i64 + i64::from(steps)).rem_euclid(windows.len() as i64) as usize]
        }
        None => position(recent).map_or(first, |at| windows[at]),
    })
}

fn focus_window(id: u64, cx: &mut App) {
    cx.background_spawn(async move {
        if let Err(err) = crate::session::focus_window(id) {
            log::error!("focus-window failed: {err:#}");
        }
    })
    .detach();
}

/// The dock's list: pinned apps in pin order first (present even when not
/// running), then everything else in first-seen order. Windows join their
/// app's entry by app_id match; unmatched windows group as raw entries.
/// Pure: the surface renders it, the tests pin it down.
pub fn dock_entries(
    apps: &[AppEntry],
    windows: &[&SessionWindow],
    focused_window: Option<u64>,
    pinned: &[String],
) -> Vec<DockEntry> {
    let mut entries: Vec<DockEntry> = Vec::new();

    // pinned skeletons, in pin order
    for pin in pinned {
        let app = find_by_id(apps, pin);
        let key = app.map_or(pin, |app| &app.id);
        if !entries.iter().any(|entry| &entry.key == key) {
            entries.push(DockEntry {
                key: key.clone(),
                label: app.map_or(pin, |app| &app.name).clone(),
                windows: Vec::new(),
                focused_window: None,
                recent_window: None,
                urgent: false,
                pinned: true,
                app: app.cloned(),
            });
        }
    }

    // windows join their entries in first-seen order
    for window in windows {
        let matched = window
            .app_id
            .as_deref()
            .filter(|app_id| !app_id.is_empty())
            .and_then(|app_id| match_app(apps, app_id));
        let (key, label, app) = match matched {
            Some(app) => (app.id.clone(), app.name.clone(), Some(app.clone())),
            None => {
                let app_id = window
                    .app_id
                    .clone()
                    .unwrap_or_else(|| "window".to_string());
                (app_id.clone(), app_id, None)
            }
        };
        match entries.iter().position(|entry| entry.key == key) {
            Some(index) => {
                entries[index].windows.push(window.id);
                entries[index].urgent |= window.is_urgent;
                if focused_window == Some(window.id) {
                    entries[index].focused_window = Some(window.id);
                }
            }
            None => entries.push(DockEntry {
                key,
                label,
                windows: vec![window.id],
                focused_window: focused_window.filter(|id| *id == window.id),
                recent_window: None,
                urgent: window.is_urgent,
                pinned: false,
                app,
            }),
        }
    }

    entries
}

/// The windows on one workspace, or all of them. One whose workspace
/// is not known is never hidden.
fn on_workspace<'a>(
    windows: &[&'a SessionWindow],
    workspace: Option<u64>,
) -> Vec<&'a SessionWindow> {
    windows
        .iter()
        .copied()
        .filter(|window| {
            workspace.is_none() || window.workspace_id.is_none() || window.workspace_id == workspace
        })
        .collect()
}

/// An app by its desktop ID: the exact one first, then in any case.
fn find_by_id<'a>(apps: &'a [AppEntry], id: &str) -> Option<&'a AppEntry> {
    apps.iter()
        .find(|app| app.id == id)
        .or_else(|| apps.iter().find(|app| app.id.eq_ignore_ascii_case(id)))
}

/// app_id → desktop entry: the desktop ID first, then the class the
/// entry says its windows use, and the name as the last resort.
pub(crate) fn match_app<'a>(apps: &'a [AppEntry], app_id: &str) -> Option<&'a AppEntry> {
    find_by_id(apps, app_id)
        .or_else(|| {
            apps.iter()
                .find(|app| app.wm_class.eq_ignore_ascii_case(app_id))
        })
        .or_else(|| {
            apps.iter()
                .find(|app| app.name.eq_ignore_ascii_case(app_id))
        })
}

/// Whether some window's app_id matches no desktop entry: the signature of
/// an app installed after the dock's last scan (its raw entry shows the
/// app_id as label, no icon, no menu). Missing app_ids (bare surfaces)
/// never match anything and are no trigger.
fn unmatched_app_ids<'a>(
    apps: &[AppEntry],
    app_ids: impl Iterator<Item = Option<&'a str>>,
) -> Vec<String> {
    let mut seen = Vec::new();
    for app_id in app_ids.flatten().filter(|id| !id.is_empty()) {
        if match_app(apps, app_id).is_none() && !seen.iter().any(|known| known == app_id) {
            seen.push(app_id.to_string());
        }
    }
    seen
}

/// The dock's window: always stretched along its screen edge (the bar's
/// pattern: sized layer surfaces never learn their own screen position,
/// but a stretched one's coordinates along the stretch axis ARE screen
/// coordinates, which the context menu's placement depends on). The visible
/// card is centered by the view; the input region covers only the card.
/// A 0 dimension on the doubly-anchored axis lets the compositor stretch.
fn dock_window_options(shape: Shape, display_id: DisplayId) -> WindowOptions {
    let across = shape.surface();
    let (anchor, width, height) = match shape.position {
        DockPosition::Bottom => (Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT, 0., across),
        DockPosition::Top => (Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, 0., across),
        DockPosition::Left => (Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM, across, 0.),
        DockPosition::Right => (Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM, across, 0.),
    };
    crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-shell-dock".into(),
        app_id: "kuma-shell-dock".into(),
        layer: Layer::Top,
        exclusive_zone: Some(px(if shape.auto_hide {
            0.
        } else {
            strip(shape.size) + shape.float()
        })),
        anchor,
        size: size(px(width), px(height)),
        display_id: Some(display_id),
        ..Default::default()
    })
}

/// Owns the dock's windows' lifecycle: one per output (keyed by the
/// compositor's output name, the surfaces map's own key), opened iff
/// enabled, recreated when its shape changes (a layer surface's anchor
/// is fixed at creation, and so is this one's size).
pub struct DockHost {
    windows: HashMap<String, WindowHandle<DockView>>,
    shape: Option<Shape>,
}

impl DockHost {
    fn sync(
        &mut self,
        niri: &Entity<SessionState>,
        settings: &Entity<Settings>,
        cx: &mut Context<Self>,
    ) {
        let (enabled, shape) = {
            let settings = settings.read(cx);
            (settings.dock.enabled, settings.dock_shape())
        };
        // with no displays there is nothing to attach to: the compositor
        // closes the surfaces immediately, so wait for the surfaces watch
        // to call again when one appears
        if cx.displays().is_empty() {
            return;
        }
        if !enabled {
            self.close(cx);
            return;
        }
        // the truth as map keys with each name's display id
        let displays: Vec<(String, DisplayId)> = cx
            .displays()
            .iter()
            .map(|display| (display_key(display), display.id()))
            .collect();
        let connected: Vec<String> = displays.iter().map(|(name, _)| name.clone()).collect();
        let dock = &settings.read(cx).dock;
        let displays: Vec<(String, DisplayId)> = displays
            .into_iter()
            .filter(|(name, _)| dock.shows_on(name, &connected))
            .collect();
        // a new shape invalidates every surface: close them all and
        // reopen them
        if self.shape != Some(shape) {
            self.close(cx);
        }
        // prune: dead handles (the output went away and the compositor
        // closed the surface) and outputs it no longer shows on
        let mut live = HashMap::new();
        for (name, window) in std::mem::take(&mut self.windows) {
            let alive = window.update(cx, |_, _, _| {}).is_ok();
            let gone = !displays.iter().any(|(key, _)| *key == name);
            if alive
                && gone
                && let Err(err) = window.update(cx, |_, window, _| window.remove_window())
            {
                log::error!("closing the dock window on {name} failed: {err:#}");
            }
            if alive && !gone {
                live.insert(name, window);
            }
        }
        self.windows = live;
        self.shape = Some(shape);
        for (name, display_id) in displays {
            // it opens behind the bar (see `ensure`), so not before it
            if self.windows.contains_key(&name) || !crate::surfaces::has_bar(&name, cx) {
                continue;
            }
            log::info!("dock: opening window on {name} at {:?}", shape.position);
            let niri = niri.clone();
            let settings = settings.clone();
            match cx.open_window_sync(dock_window_options(shape, display_id), |_, cx| {
                cx.new(|cx| DockView::new(name.clone(), niri, settings, shape, cx))
            }) {
                Ok(handle) => {
                    self.windows.insert(name, handle);
                }
                Err(err) => log::error!("failed to open dock window on {name}: {err:#}"),
            }
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        let outputs: Vec<String> = self.windows.keys().cloned().collect();
        self.close_on(&outputs, cx);
    }

    fn close_on(&mut self, outputs: &[String], cx: &mut Context<Self>) {
        for output in outputs {
            if let Some(window) = self.windows.remove(output)
                && let Err(err) = window.update(cx, |_, window, _| window.remove_window())
            {
                log::error!("closing dock window failed: {err:#}");
            }
        }
    }
}

/// Keeps the `DockHost` entity alive for the whole session: entities drop
/// with their last handle, and a dropped host takes its settings observer
/// with it; position changes would flip the view's orientation while the
/// window itself never moved. The field is intentionally never read: holding
/// the handle is the whole job.
struct DockHostGlobal(#[allow(dead_code)] Entity<DockHost>);
impl gpui::Global for DockHostGlobal {}
/// Start the dock: one host entity observing settings, syncing the window.
pub fn run(niri: Entity<SessionState>, settings: Entity<Settings>, cx: &mut App) {
    let observer_niri = niri.clone();
    let host = cx.new(|cx| {
        cx.observe(
            &settings,
            move |this: &mut DockHost, settings: Entity<Settings>, cx| {
                this.sync(&observer_niri, &settings, cx);
            },
        )
        .detach();
        DockHost {
            windows: HashMap::new(),
            shape: None,
        }
    });
    // the windows open with the first surfaces check, after the bar's
    cx.set_global(DockHostGlobal(host));
}

/// The surfaces watch's dock arm: re-run the sync, which no-ops while
/// the window is alive and recreates it when it died with its output.
///
/// The compositor gives the screen edge to whichever surface came first,
/// and panels are placed as if that is the bar. So the dock on an output
/// with a new bar is opened again, behind it.
pub fn ensure(
    niri: &Entity<SessionState>,
    settings: &Entity<Settings>,
    new_bars: &[String],
    cx: &mut App,
) {
    let Some(host) = cx
        .try_global::<DockHostGlobal>()
        .map(|global| global.0.clone())
    else {
        return;
    };
    host.update(cx, |host, cx| {
        host.close_on(new_bars, cx);
        host.sync(niri, settings, cx)
    });
}

/// The dock surface: a rounded card of entries centered on a stretched,
/// otherwise transparent strip at the screen edge.
pub struct DockView {
    /// This surface's own output (the compositor's name): what its
    /// clicks name when they open a panel, so the panel opens on the
    /// dock that was clicked.
    output: String,
    niri: Entity<SessionState>,
    settings: Entity<Settings>,
    apps: Vec<AppEntry>,
    /// Whether the first scan has landed. Before it, every pin would
    /// look like a missing app.
    scanned: bool,
    icons: HashMap<String, Option<IconImage>>,
    /// The last rescan attempt and whether one is in flight: rescans are
    /// rate limited and single-filed (see [`unmatched_app_ids`]).
    last_app_scan: Option<Instant>,
    scan_in_flight: bool,
    /// Apps changed during a scan: what it read may be out of date, so
    /// another follows it.
    scan_again: bool,
    /// Consecutive fruitless rescans for an unchanged unmatched set:
    /// past the cap the dock stops rescanning, because many windows
    /// (bare terminals, toolkit helper surfaces) match no desktop
    /// file permanently and the 5s scan would run for the session's
    /// whole life. The counter resets when the unmatched set changes
    /// (a newly opened window's id) or clears (the window closed), so
    /// an app that actually installs still gets its scan.
    fruitless_scans: usize,
    last_unmatched: Vec<String>,
    /// The shape this surface was opened for.
    shape: Shape,
    /// The last layout given to the compositor, and whether the dock
    /// was showing: gates the input region and the space kept clear of
    /// windows.
    applied: Option<(Layout, bool)>,
    /// Whether the pointer is on the dock or its screen edge.
    over: bool,
    /// Whether the dock shows. Always, unless it hides by itself.
    showing: bool,
    /// The wait to show or hide it. Dropping it ends the wait.
    wait: Option<gpui::Task<()>>,
    /// How far a crowded dock is scrolled.
    scrolled: f32,
    drag: Option<DragState>,
    /// A menu was opened here: no tooltip until the pointer is back
    /// from it, or it would cover the menu.
    menu_open: bool,
    /// The scroll over the dock so far, by the app's key.
    scroll: ScrollSteps<String>,
}

/// Resolve a batch of (desktop ID, icon-name) pairs through the image
/// registry: stable Arcs, one atlas tile per icon, shared with every other
/// resolver of the same name (ADR-0016).
pub fn decode_icons(keys: Vec<(String, String)>, pixels: u32) -> Vec<(String, Option<IconImage>)> {
    keys.into_iter()
        .map(|(id, icon)| {
            let icon = crate::imaging::resolve(&icon, pixels).map(|shared| shared.clone_shared());
            (id, icon)
        })
        .collect()
}

impl DockView {
    pub fn new(
        output: String,
        niri: Entity<SessionState>,
        settings: Entity<Settings>,
        shape: Shape,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&niri, |_, _, cx| cx.notify()).detach();
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        // before the first scan, so it can't miss an install
        let changes = crate::app_watch::changes(cx);
        cx.observe(&changes, |this, _, cx| this.scan_apps(cx))
            .detach();

        let pixels = icon_pixels(shape.size);
        // the desktop scan is a readdir over several trees plus a read
        // of every .desktop file: it belongs off construction, and the
        // dock paints its cells when the scan lands (the rescan below
        // keeps it fresh after that)
        cx.spawn(async move |this, cx| {
            let apps = cx.background_spawn(async move { load_apps_by_id() }).await;
            let Ok(icon_keys) = this.update(cx, |this, cx| {
                this.apps = apps;
                this.scanned = true;
                cx.notify();
                this.apps
                    .iter()
                    .map(|app| (app.id.clone(), app.icon.clone()))
                    .collect()
            }) else {
                return;
            };
            let decoded = cx
                .background_spawn(async move { decode_icons(icon_keys, pixels) })
                .await;
            for (id, icon) in decoded {
                let _ = this.update(cx, |this, _| {
                    this.icons.insert(id, icon);
                });
            }
            // one notify for the batch: per-icon notifies would wake
            // every observer once per icon for a repaint each
            let _ = this.update(cx, |this, cx| this.scan_finished(cx));
        })
        .detach();

        Self {
            output,
            niri,
            settings,
            apps: Vec::new(),
            scanned: false,
            icons: HashMap::new(),
            last_app_scan: None,
            // the one just started
            scan_in_flight: true,
            scan_again: false,
            fruitless_scans: 0,
            last_unmatched: Vec::new(),
            shape,
            applied: None,
            over: false,
            showing: !shape.auto_hide,
            wait: None,
            scrolled: 0.,
            drag: None,
            menu_open: false,
            scroll: ScrollSteps::default(),
        }
    }

    /// A window matched no desktop entry: the app may have installed after
    /// the dock's startup scan. Rescan (rate limited) and adopt the fresh
    /// list; the registry's fast path makes re-resolving known icons a
    /// map probe.
    fn rescan_apps(&mut self, cx: &mut Context<Self>) {
        if self.scan_in_flight
            || self
                .last_app_scan
                .is_some_and(|at| at.elapsed() < APP_SCAN_EVERY)
        {
            return;
        }
        self.last_app_scan = Some(Instant::now());
        // it either matches the set (the render resets on the change
        // or the cleared list) or is fruitless, which is one strike
        // closer to the give-up cap
        self.fruitless_scans += 1;
        self.scan_apps(cx);
    }

    fn scan_finished(&mut self, cx: &mut Context<Self>) {
        self.scan_in_flight = false;
        if std::mem::take(&mut self.scan_again) {
            self.scan_apps(cx);
        }
        cx.notify();
    }

    /// Read the installed apps again: now, or after the scan under way.
    fn scan_apps(&mut self, cx: &mut Context<Self>) {
        if self.scan_in_flight {
            self.scan_again = true;
            return;
        }
        self.scan_in_flight = true;
        let pixels = icon_pixels(self.shape.size);
        cx.spawn(async move |this, cx| {
            let apps = cx.background_spawn(async move { load_apps_by_id() }).await;
            let keys: Vec<(String, String)> = apps
                .iter()
                .map(|app| (app.id.clone(), app.icon.clone()))
                .collect();
            let decoded = cx
                .background_spawn(async move { decode_icons(keys, pixels) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let live: std::collections::HashSet<&str> =
                    apps.iter().map(|app| app.id.as_str()).collect();
                this.icons.retain(|key, _| live.contains(key.as_str()));
                for (id, icon) in decoded {
                    this.icons.insert(id, icon);
                }
                this.apps = apps;
                this.scanned = true;
                this.scan_finished(cx);
            });
        })
        .detach();
    }
}

impl Render for DockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.settings.read(cx);
        let pinned = settings.dock.shown_pins(&self.apps);

        let niri = self.niri.read(cx);
        let windows = niri.windows();
        let focused = niri.focused_window().map(|window| window.id);
        let workspace = niri
            .workspaces_on(&self.output)
            .into_iter()
            .find(|workspace| settings.dock.this_workspace && workspace.is_active)
            .map(|workspace| workspace.id);
        let launcher = settings.dock.launcher;

        let mut entries = if self.scanned {
            dock_entries(
                &self.apps,
                &on_workspace(&windows, workspace),
                focused,
                &pinned,
            )
        } else {
            Vec::new()
        };
        for entry in &mut entries {
            entry.recent_window = entry
                .windows
                .iter()
                .copied()
                .filter(|&id| niri.focus_rank(id) > 0)
                .max_by_key(|&id| niri.focus_rank(id));
        }
        let pins = entries.iter().filter(|entry| entry.pinned).count();
        let running = entries.len() - pins;
        let mut all_entries = Vec::new();
        if launcher {
            all_entries.push(launcher_entry());
        }
        all_entries.extend(entries);

        // a window matching no entry means an app may have installed after
        // the startup scan: rescan so its entry grows icon, label, and menu
        // (checked after the entries build: the rescan needs cx mutably,
        // and the entries above are already owned). The rescan gives up
        // after a few fruitless rounds for an unchanged unmatched set:
        // without the cap, one bare-terminal window costs a full
        // applications-dir walk every 5 seconds for the session's life
        let unmatched = unmatched_app_ids(&self.apps, windows.iter().map(|w| w.app_id.as_deref()));
        if unmatched != self.last_unmatched {
            self.fruitless_scans = 0;
            self.last_unmatched = unmatched.clone();
        }
        if !unmatched.is_empty() && self.fruitless_scans < APP_SCAN_GIVE_UP {
            self.rescan_apps(cx);
        }

        // an element's own hover goes by the last position the window
        // saw, which stays after the pointer leaves. The compositor says
        // when it enters and leaves, and each one draws the window again
        let over = window.is_window_hovered();
        if over != self.over {
            self.over = over;
            self.pointer_moved(over, cx);
        }

        let shape = self.shape;
        let horizontal = shape.position.is_horizontal();
        let viewport = window.viewport_size();
        let edge = f32::from(if horizontal {
            viewport.width
        } else {
            viewport.height
        });
        let layout = Layout::new(shape.size, launcher, pins, running, edge);
        self.scrolled = self.scrolled.clamp(0., layout.overflow());
        // the card, and the space between it and the screen edge
        let depth = strip(layout.size) + shape.float();
        let showing = self.showing;
        if self.applied != Some((layout, showing)) && edge > 0. {
            // the rest of the surface is clear, and passes clicks through
            let across = f32::from(if horizontal {
                viewport.height
            } else {
                viewport.width
            });
            let region = |start: f32, length: f32, depth: f32| {
                let near = match shape.position {
                    DockPosition::Top | DockPosition::Left => 0.,
                    DockPosition::Bottom | DockPosition::Right => across - depth,
                };
                if horizontal {
                    Bounds {
                        origin: point(px(start), px(near)),
                        size: size(px(length), px(depth)),
                    }
                } else {
                    Bounds {
                        origin: point(px(near), px(start)),
                        size: size(px(depth), px(length)),
                    }
                }
            };
            let mut regions = Vec::new();
            if showing {
                regions.push(region(layout.offset, layout.length, depth));
            }
            // the edge stays while the dock shows: without it, a pointer
            // resting beside the dock would call and lose it in turn
            if shape.auto_hide {
                regions.push(region(0., edge, EDGE));
            }
            window.set_input_region(Some(&regions));
            let resized = self
                .applied
                .is_none_or(|(applied, _)| applied.size != layout.size);
            if resized && !shape.auto_hide {
                window.set_exclusive_zone(px(depth));
            }
            self.applied = Some((layout, showing));
        }
        // a drag can end without a release here
        if !cx.has_active_drag() {
            self.drag = None;
        }

        let theme = crate::theme::current();
        let radius = px(crate::panel::CORNER_RADIUS);
        // the card's own rounding, square against the screen edge
        let round = |el: Div| match (shape.attached, shape.position) {
            (false, _) => el.rounded(radius),
            (true, DockPosition::Bottom) => el.rounded_t(radius),
            (true, DockPosition::Top) => el.rounded_b(radius),
            (true, DockPosition::Left) => el.rounded_r(radius),
            (true, DockPosition::Right) => el.rounded_l(radius),
        };
        let scrolled = self.scrolled;

        let mut items: Vec<gpui::AnyElement> = Vec::new();
        for (index, entry) in all_entries.into_iter().enumerate() {
            let middle = layout.start(index) - scrolled + layout.size.cell() / 2.;
            let middle = layout.offset + middle.clamp(0., layout.length);
            let icon = dock_icon(
                entry,
                &self.icons,
                shape,
                layout,
                middle,
                over,
                over && !self.menu_open,
                cx,
            );
            items.push(
                along(icon.absolute(), horizontal, layout.start(index) - scrolled)
                    .into_any_element(),
            );
        }
        let middle = shape.float() + strip(layout.size) / 2.;
        // a thin bar across the dock, centered on it
        let bar = |at: f32, thick: f32, long: f32| {
            let el = along(div().absolute(), horizontal, at - scrolled);
            let el = from_edge(el, shape.position, middle - long / 2.);
            if horizontal {
                el.w(px(thick)).h(px(long))
            } else {
                el.h(px(thick)).w(px(long))
            }
        };
        if let Some(at) = layout.divider() {
            items.push(
                bar(at, DIVIDER, 32.)
                    .bg(rgb(theme.divider))
                    .into_any_element(),
            );
        }
        if let Some(DragState {
            spot: Spot::Place(place),
            key,
            ..
        }) = &self.drag
        {
            // the gaps beside a pin are where it already is
            let from = pin_index(&pinned, key);
            if from.is_none_or(|from| *place != from && *place != from + 1) {
                items.push(
                    bar(
                        layout.gap_middle(*place) - DROP_LINE / 2.,
                        DROP_LINE,
                        layout.size.cell() - 8.,
                    )
                    .rounded_full()
                    .bg(rgb(theme.accent))
                    .into_any_element(),
                );
            }
        }
        // where there is more to scroll to, the end fades into the card
        for (more, first, at, from, to) in [
            (scrolled > 0., true, 0., 1., 0.),
            (
                scrolled < layout.overflow(),
                false,
                layout.length - FADE,
                0.,
                1.,
            ),
        ] {
            if !more {
                continue;
            }
            // and keeps the card's corners at that end
            let round = |el: Div| match (shape.position, first) {
                _ if !shape.attached => match (horizontal, first) {
                    (true, true) => el.rounded_l(radius),
                    (true, false) => el.rounded_r(radius),
                    (false, true) => el.rounded_t(radius),
                    (false, false) => el.rounded_b(radius),
                },
                (DockPosition::Bottom, true) | (DockPosition::Right, true) => el.rounded_tl(radius),
                (DockPosition::Bottom, false) | (DockPosition::Left, true) => el.rounded_tr(radius),
                (DockPosition::Top, true) | (DockPosition::Right, false) => el.rounded_bl(radius),
                (DockPosition::Top, false) | (DockPosition::Left, false) => el.rounded_br(radius),
            };
            let shade = |amount| gpui::Hsla::from(rgba(theme.panel_bg)).opacity(amount);
            let fade = along(div().absolute(), horizontal, at);
            let fade = round(from_edge(fade, shape.position, shape.float()));
            items.push(
                if horizontal {
                    fade.w(px(FADE)).h(px(strip(layout.size)))
                } else {
                    fade.h(px(FADE)).w(px(strip(layout.size)))
                }
                .bg(gpui::linear_gradient(
                    if horizontal { 90. } else { 180. },
                    gpui::linear_color_stop(shade(from), 0.),
                    gpui::linear_color_stop(shade(to), 1.),
                ))
                .into_any_element(),
            );
        }

        let card = along(div().absolute(), horizontal, layout.offset);
        let card = from_edge(card, shape.position, shape.float());
        let card = if horizontal {
            card.w(px(layout.length)).h(px(strip(layout.size)))
        } else {
            card.h(px(layout.length)).w(px(strip(layout.size)))
        };
        // over the card, and on to the screen edge: so do clicks
        let reach = along(div().id("dock-items").absolute(), horizontal, layout.offset);
        let reach = from_edge(reach, shape.position, 0.).overflow_hidden();
        let reach = if horizontal {
            reach.w(px(layout.length)).h(px(depth))
        } else {
            reach.h(px(layout.length)).w(px(depth))
        };

        let label = self.drag.as_ref().map(|drag| {
            let text = if drag.spot == Spot::Off {
                format!("Unpin {}", drag.label)
            } else {
                drag.label.clone()
            };
            let length = if horizontal {
                kit::text_width(&text, design::TEXT_SMALL, window) + 2. * design::SPACE_MD
            } else {
                DRAG_LABEL_HEIGHT
            };
            let at = (drag.along - length / 2.).clamp(0., (edge - length).max(0.));
            let el = along(div().absolute(), horizontal, at);
            from_edge(el, shape.position, depth + design::SPACE_SM)
                .flex()
                .items_center()
                .h(px(DRAG_LABEL_HEIGHT))
                .max_w(px(if horizontal {
                    edge
                } else {
                    shape.room() - 2. * design::SPACE_SM
                }))
                .px(px(design::SPACE_MD))
                .rounded(px(design::RADIUS_CONTROL))
                .bg(rgb(theme.panel_bg >> 8))
                .text_size(px(design::TEXT_SMALL))
                .text_color(rgb(theme.text))
                .child(div().truncate().child(text))
        });

        let back = cx.listener(|this, _: &gpui::MouseMoveEvent, _, cx| {
            if this.menu_open && !crate::panel::is_open(&crate::panel::PanelKind::DockMenu, cx) {
                this.menu_open = false;
                cx.notify();
            }
        });
        div()
            .id("dock")
            .size_full()
            .relative()
            .on_mouse_move(back)
            .on_drag_move::<DockDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<DockDrag>, window, cx| {
                    let drag = event.drag(cx).clone();
                    this.drag_moved(&drag, event.event.position, window, cx);
                },
            ))
            // a release off the surface is outside its bounds
            .capture_any_mouse_up(cx.listener(|this, _, _, cx| this.drag_ended(cx)))
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| this.drag_ended(cx)),
            )
            .when(showing, |el| {
                el.child(round(card).bg(rgba(theme.panel_bg))).child(
                    reach
                        // an app's own menu stops here
                        .on_aux_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                            if !event.is_right_click() {
                                return;
                            }
                            let at = event.position();
                            open_dock_menu(
                                DockMenuContext::dock(),
                                &this.output,
                                f32::from(at.x),
                                f32::from(at.y),
                                shape.position,
                                depth,
                                (layout.offset, layout.length),
                                cx,
                            );
                            this.menu_open = true;
                            cx.notify();
                        }))
                        .when(layout.overflow() > 0., |el| {
                            el.on_scroll(cx.listener(
                                move |this, event: &gpui::ScrollEvent, _, cx| {
                                    let delta = event.delta.pixel_delta(px(layout.size.cell()));
                                    // a wheel only goes one way, so it moves a
                                    // dock on any edge
                                    let moved = if delta.x.abs() > delta.y.abs() {
                                        delta.x
                                    } else {
                                        delta.y
                                    };
                                    let to = this.scrolled - f32::from(moved);
                                    this.scrolled = to.clamp(0., layout.overflow());
                                    cx.notify();
                                },
                            ))
                        })
                        .children(items),
                )
            })
            .children(label)
    }
}

/// The height of a dragged app's label.
const DRAG_LABEL_HEIGHT: f32 = 32.;

/// Place an element along the dock's edge.
fn along<E: Styled>(el: E, horizontal: bool, at: f32) -> E {
    if horizontal {
        el.left(px(at))
    } else {
        el.top(px(at))
    }
}

/// Place an element this far from the dock's edge.
fn from_edge<E: Styled>(el: E, position: DockPosition, at: f32) -> E {
    match position {
        DockPosition::Bottom => el.bottom(px(at)),
        DockPosition::Top => el.top(px(at)),
        DockPosition::Left => el.left(px(at)),
        DockPosition::Right => el.right(px(at)),
    }
}

impl DockView {
    /// The pointer came onto the dock or its screen edge, or left.
    fn pointer_moved(&mut self, over: bool, cx: &mut Context<Self>) {
        self.wait = None;
        if !self.shape.auto_hide || over == self.showing {
            return;
        }
        self.wait = Some(cx.spawn(async move |this, cx| {
            loop {
                let wait = if over { SHOW_AFTER } else { HIDE_AFTER };
                cx.background_executor().timer(wait).await;
                let done = this.update(cx, |this, cx| {
                    // a drag and the dock's own menu take the pointer
                    let menu = this.menu_open
                        && crate::panel::is_open(&crate::panel::PanelKind::DockMenu, cx);
                    if !over && (menu || cx.has_active_drag()) {
                        return false;
                    }
                    this.showing = over;
                    cx.notify();
                    true
                });
                if done.unwrap_or(true) {
                    break;
                }
            }
        }));
    }

    fn drag_moved(
        &mut self,
        drag: &DockDrag,
        at: gpui::Point<gpui::Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some((layout, _)) = self.applied else {
            return;
        };
        let viewport = window.viewport_size();
        let (along, across) = match self.shape.position {
            DockPosition::Bottom => (at.x, viewport.height - at.y),
            DockPosition::Top => (at.x, at.y),
            DockPosition::Left => (at.y, at.x),
            DockPosition::Right => (at.y, viewport.width - at.x),
        };
        let along = f32::from(along);
        let state = DragState {
            key: drag.key.clone(),
            label: drag.label.clone(),
            along,
            spot: layout.spot(
                self.shape,
                along,
                f32::from(across),
                self.scrolled,
                drag.pinned,
            ),
        };
        if self.drag.as_ref() != Some(&state) {
            self.drag = Some(state);
            cx.notify();
        }
    }

    fn drag_ended(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        cx.notify();
        let shown = self.settings.read(cx).dock.shown_pins(&self.apps);
        self.settings.update(cx, |settings, cx| match drag.spot {
            Spot::Place(place) => settings.dock_place(&drag.key, place, &shown, cx),
            Spot::Off => settings.dock_unpin(&drag.key, &shown, cx),
            Spot::Nowhere => {}
        });
    }
}

/// The launcher fixture: the dock's permanent first cell.
fn launcher_entry() -> DockEntry {
    DockEntry {
        key: LAUNCHER_KEY.to_string(),
        label: "Apps".to_string(),
        windows: Vec::new(),
        focused_window: None,
        recent_window: None,
        urgent: false,
        pinned: false,
        app: None,
    }
}

/// The right-click target on a dock cell, consumed by [`DockMenuView`].
#[derive(Clone)]
pub struct DockMenuContext {
    pub key: String,
    pub label: String,
    pub pinned: bool,
    /// The pinned app is not installed.
    pub missing: bool,
    /// False for a window that matches no app.
    pub can_pin: bool,
    pub app: Option<AppEntry>,
    /// Its windows when the menu opened. The menu's own surface can take
    /// the focus, so the focused one is remembered too.
    pub windows: Vec<u64>,
    pub focused: Option<u64>,
    /// The pins on show when the menu opened.
    pub shown: Vec<String>,
    /// The screen the menu is on, whose workspaces it lists.
    pub output: Option<String>,
}

impl DockMenuContext {
    /// The dock itself: the launcher button, or where there is no app.
    fn dock() -> Self {
        Self {
            key: LAUNCHER_KEY.into(),
            label: "Dock".into(),
            pinned: false,
            missing: false,
            can_pin: false,
            app: None,
            windows: Vec::new(),
            focused: None,
            shown: Vec::new(),
            output: None,
        }
    }
}

/// What a dock menu's row does.
#[derive(Clone, Debug, PartialEq)]
enum MenuAct {
    Focus(u64),
    NewWindow,
    /// One of the app's own shortcuts: its command.
    Shortcut(String),
    Pin,
    Unpin,
    Close(Vec<u64>),
    DockSettings,
    /// Show the workspaces the app can open on.
    Workspaces,
    /// Back from them.
    Back,
    /// Open the app there from now on, or wherever you are. The id is
    /// the workspace's, for a number.
    Pick(Option<WorkspacePick>, Option<u64>),
}

#[derive(Clone, Debug, PartialEq)]
enum MenuItem {
    Divider,
    Row {
        label: String,
        current: bool,
        act: MenuAct,
        /// A workspace's number, before the label.
        lead: Option<String>,
        /// What is chosen, after the label, for a row that opens more.
        value: Option<String>,
    },
    /// A line of small print.
    Note(String),
}

/// A plain row.
fn menu_row(label: &str, act: MenuAct) -> MenuItem {
    full_row(label, act, false, None, None)
}

fn full_row(
    label: &str,
    act: MenuAct,
    current: bool,
    lead: Option<String>,
    value: Option<String>,
) -> MenuItem {
    MenuItem::Row {
        label: label.to_string(),
        current,
        act,
        lead,
        value,
    }
}

/// What a numbers-only workspace list says.
const NAME_TO_KEEP: &str =
    "Name a workspace to keep it, as numbers change when workspaces come and go.";

/// The workspaces an app can open on: any, then each on the screen in
/// order. A pick that is not on the screen is listed after them, so the
/// menu still says what is chosen.
fn workspace_items(
    label: &str,
    pick: Option<&WorkspacePick>,
    workspaces: &[&Workspace],
) -> Vec<MenuItem> {
    let mut items = vec![
        menu_row(&format!("Open {label} on"), MenuAct::Back),
        full_row(
            "Any workspace",
            MenuAct::Pick(None, None),
            pick.is_none(),
            Some(String::new()),
            None,
        ),
        MenuItem::Divider,
    ];
    let mut found = false;
    for workspace in workspaces {
        let this = crate::app_workspaces::pick_for(workspace);
        let current = pick == Some(&this);
        found |= current;
        items.push(full_row(
            &this.label(),
            MenuAct::Pick(Some(this.clone()), Some(workspace.id)),
            current,
            Some(workspace.idx.to_string()),
            None,
        ));
    }
    if let Some(pick) = pick.filter(|_| !found) {
        items.push(full_row(
            &pick.label(),
            MenuAct::Pick(Some(pick.clone()), None),
            true,
            Some(String::new()),
            None,
        ));
    }
    if workspaces
        .iter()
        .any(|workspace| workspace.own_name().is_none())
    {
        items.push(MenuItem::Divider);
        items.push(MenuItem::Note(NAME_TO_KEEP.into()));
    }
    items
}

/// A dock menu's rows: the open windows, what the app can open, then
/// what changes the dock or closes windows. `windows` is each open
/// window's ID and title. `workspace` is the workspace the app opens
/// on, where the menu offers to choose one.
fn menu_items(
    context: &DockMenuContext,
    windows: &[(u64, String)],
    workspace: Option<String>,
) -> Vec<MenuItem> {
    let row = menu_row;
    if context.key == LAUNCHER_KEY {
        return vec![row("Dock settings", MenuAct::DockSettings)];
    }
    let open = windows
        .iter()
        .map(|(id, title)| {
            full_row(
                title,
                MenuAct::Focus(*id),
                context.focused == Some(*id),
                None,
                None,
            )
        })
        .collect();
    let mut launch = Vec::new();
    if let Some(app) = &context.app {
        launch.push(row("New window", MenuAct::NewWindow));
        // the app's own New window is the row above
        for (name, exec) in &app.actions {
            if Some(exec.as_str()) != app.new_window() {
                launch.push(row(name, MenuAct::Shortcut(exec.clone())));
            }
        }
    }
    let mut manage = Vec::new();
    if let Some(workspace) = workspace {
        manage.push(full_row(
            "Open on workspace",
            MenuAct::Workspaces,
            false,
            None,
            Some(workspace),
        ));
    }
    if context.missing {
        manage.push(row("Remove from dock", MenuAct::Unpin));
    } else if context.pinned {
        manage.push(row("Unpin from dock", MenuAct::Unpin));
    } else if context.can_pin {
        manage.push(row("Pin to dock", MenuAct::Pin));
    }
    let ids: Vec<u64> = windows.iter().map(|(id, _)| *id).collect();
    match ids.len() {
        0 => {}
        1 => manage.push(row("Close window", MenuAct::Close(ids))),
        _ => manage.push(row("Close all windows", MenuAct::Close(ids))),
    }

    let mut items = Vec::new();
    for group in [open, launch, manage] {
        if !items.is_empty() && !group.is_empty() {
            items.push(MenuItem::Divider);
        }
        items.extend(group);
    }
    items
}

/// The narrowest and widest a menu gets, and the tallest before it
/// scrolls.
const MENU_MIN_WIDTH: f32 = 180.;
const MENU_MAX_WIDTH: f32 = 320.;
const MENU_MAX_HEIGHT: f32 = 480.;
/// The mark beside the window in use.
const CURRENT_MARK: f32 = 8.;
/// The column for a workspace's number, or the way back.
const LEAD_WIDTH: f32 = 16.;
/// The arrow on a row that opens more.
const CHEVRON: f32 = 14.;

/// The right-click menu on a dock cell, beside the dock at the pointer.
/// It fits its rows, and joins the dock where there is room.
pub struct DockMenuView {
    settings: Entity<Settings>,
    session: Entity<SessionState>,
    context: Option<DockMenuContext>,
    geometry: crate::panel::PanelGeometry,
    /// The measured height of the rows.
    height: f32,
    /// Showing the workspaces the app can open on.
    picking: bool,
}

impl DockMenuView {
    pub fn new(
        context: Option<DockMenuContext>,
        settings: Entity<Settings>,
        session: Entity<SessionState>,
        cx: &mut Context<Self>,
        geometry: crate::panel::PanelGeometry,
    ) -> Self {
        // titles change and windows close while it is open
        cx.observe(&session, |_, _, cx| cx.notify()).detach();
        Self {
            settings,
            session,
            context,
            height: geometry.height,
            geometry,
            picking: false,
        }
    }

    /// The workspaces on the menu's screen, in order.
    fn screen_workspaces<'a>(&self, session: &'a SessionState) -> Vec<&'a Workspace> {
        let output = self
            .context
            .as_ref()
            .and_then(|context| context.output.as_deref())
            .or(session.focused_output());
        let mut workspaces: Vec<&Workspace> = match output {
            Some(output) => session.workspaces_on(output),
            None => session.workspaces().iter().collect(),
        };
        workspaces.sort_by_key(|workspace| workspace.idx);
        workspaces
    }

    fn act(&mut self, act: &MenuAct, cx: &mut Context<Self>) {
        let Some(context) = &self.context else {
            return;
        };
        let launched = match (act, &context.app) {
            (MenuAct::NewWindow, Some(app)) => Some(launch_new_window(app)),
            (MenuAct::Shortcut(exec), Some(app)) => Some(launch_action(app, exec)),
            _ => None,
        };
        if let Some(launched) = launched {
            report_launch(&context.label, launched, cx);
        }
        match act {
            MenuAct::Focus(id) => focus_window(*id, cx),
            MenuAct::Pin => self.settings.update(cx, |settings, cx| {
                settings.dock_pin(&context.key, &context.shown, cx);
            }),
            MenuAct::Unpin => self.settings.update(cx, |settings, cx| {
                settings.dock_unpin(&context.key, &context.shown, cx);
            }),
            MenuAct::Close(ids) => {
                let ids = ids.clone();
                cx.background_spawn(async move {
                    for id in ids {
                        if let Err(err) = crate::session::close_window(id) {
                            log::error!("close-window failed: {err:#}");
                        }
                    }
                })
                .detach();
            }
            MenuAct::DockSettings => {
                // takes the menu's place, on the same screen
                crate::settings_view::choose_page(crate::settings_view::Page::Dock, cx);
                crate::panel::switch_panel(crate::panel::PanelKind::Settings, cx);
                return;
            }
            MenuAct::Workspaces | MenuAct::Back => {
                self.picking = *act == MenuAct::Workspaces;
                cx.notify();
                return;
            }
            MenuAct::Pick(pick, workspace) => {
                let Some(app) = &context.app else {
                    return;
                };
                if let (Some(WorkspacePick::Number(number)), Some(workspace)) = (pick, workspace) {
                    crate::app_workspaces::bind(*workspace, *number);
                }
                let id = app.id.clone();
                let pick = pick.clone();
                self.settings.update(cx, |settings, cx| {
                    settings.set_app_workspace(&id, pick, cx);
                });
            }
            MenuAct::NewWindow | MenuAct::Shortcut(_) => {}
        }
        crate::panel::close_panels(cx);
    }
}

impl Render for DockMenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, items) = match &self.context {
            Some(context) => {
                let windows: Vec<(u64, String)> = self
                    .session
                    .read(cx)
                    .windows()
                    .into_iter()
                    .filter(|window| context.windows.contains(&window.id))
                    .map(|window| {
                        let title = window.title.clone().filter(|title| !title.is_empty());
                        (window.id, title.unwrap_or_else(|| context.label.clone()))
                    })
                    .collect();
                let title = if context.missing {
                    format!("{} (not installed)", context.label)
                } else {
                    context.label.clone()
                };
                let session = self.session.read(cx);
                let workspaces = self.screen_workspaces(session);
                let pick = context
                    .app
                    .as_ref()
                    .and_then(|app| self.settings.read(cx).app_workspace(&app.id));
                if self.picking && context.app.is_some() {
                    (
                        String::new(),
                        workspace_items(&context.label, pick, &workspaces),
                    )
                } else {
                    // only an app can be told where to open, and only
                    // where there are workspaces
                    let workspace = (context.app.is_some() && !workspaces.is_empty()).then(|| {
                        pick.map(WorkspacePick::label)
                            .unwrap_or_else(|| "Any".to_string())
                    });
                    (title, menu_items(context, &windows, workspace))
                }
            }
            None => (String::new(), Vec::new()),
        };

        // the widest line decides; small print wraps
        let mut text = kit::text_width(&title, design::TEXT_SMALL, window);
        for item in &items {
            if let MenuItem::Row {
                label,
                current,
                lead,
                value,
                act,
            } = item
            {
                let mut width = kit::text_width(label, design::TEXT_BODY, window);
                if *current {
                    width += CURRENT_MARK + design::SPACE_SM;
                }
                if lead.is_some() || *act == MenuAct::Back {
                    width += LEAD_WIDTH + design::SPACE_SM;
                }
                if let Some(value) = value {
                    width += kit::text_width(value, design::TEXT_BODY, window)
                        + 2. * design::SPACE_SM
                        + CHEVRON;
                }
                text = text.max(width);
            }
        }
        let body = (text.ceil() + 2. * (design::SPACE_MD + kit::MENU_PADDING))
            .clamp(MENU_MIN_WIDTH, MENU_MAX_WIDTH);
        let coves = 2. * self.geometry.cove;
        let horizontal = self.settings.read(cx).dock.position.is_horizontal();
        self.geometry.width = if horizontal { body + coves } else { body };
        self.geometry.height = if horizontal {
            self.height
        } else {
            self.height + coves
        };

        let theme = crate::theme::current();
        let rows: Vec<gpui::AnyElement> = items
            .into_iter()
            .enumerate()
            .map(|(index, item)| match item {
                MenuItem::Divider => kit::menu_divider().into_any_element(),
                MenuItem::Note(note) => div()
                    .flex_none()
                    .px(px(design::SPACE_MD))
                    .py(px(design::SPACE_XS))
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(theme.text_dim))
                    .child(note)
                    .into_any_element(),
                MenuItem::Row {
                    label,
                    current,
                    act,
                    lead,
                    value,
                } => kit::menu_row(format!("dock-menu-{index}"), label)
                    .when(act == MenuAct::Back, |el| {
                        el.text_color(rgb(theme.text_dim)).child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(px(design::SPACE_MD))
                                .flex()
                                .items_center()
                                .child(
                                    svg()
                                        .path("icons/chevron-left.svg")
                                        .size(px(CHEVRON))
                                        .text_color(rgb(theme.text_dim)),
                                ),
                        )
                    })
                    .when(act == MenuAct::Back || lead.is_some(), |el| {
                        el.pl(px(design::SPACE_MD + LEAD_WIDTH + design::SPACE_SM))
                    })
                    .when_some(lead, |el, lead| {
                        el.child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(px(design::SPACE_MD))
                                .w(px(LEAD_WIDTH))
                                .flex()
                                .items_center()
                                .text_color(rgb(theme.text_dim))
                                .child(lead),
                        )
                    })
                    .when_some(value, |el, value| {
                        el.child(
                            div()
                                .flex_none()
                                .text_color(rgb(theme.text_dim))
                                .child(value),
                        )
                        .child(
                            svg()
                                .flex_none()
                                .path("icons/chevron-right.svg")
                                .size(px(CHEVRON))
                                .text_color(rgb(theme.text_dim)),
                        )
                    })
                    .when(current, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .size(px(CURRENT_MARK))
                                .rounded_full()
                                .bg(rgb(crate::theme::current().accent)),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.act(&act, cx)))
                    .into_any_element(),
            })
            .collect();
        let content = div()
            .id("dock-menu")
            .flex()
            .flex_col()
            .w(px(body))
            .max_h(px(MENU_MAX_HEIGHT))
            .overflow_y_scroll()
            .p(px(kit::MENU_PADDING))
            .when(!title.is_empty(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .px(px(design::SPACE_MD))
                        .py(px(design::SPACE_XS))
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(theme.text_dim))
                        .truncate()
                        .child(title),
                )
            })
            .children(rows);
        crate::panel::measured_chrome(self.geometry, content, |this| &mut this.height, window, cx)
    }
}

/// Open the dock context menu beside the dock at the pointer. `x`/`y` are
/// the pointer in dock-window coordinates; `output` is the dock surface's
/// own output, which the menu's panel targets.
pub fn open_dock_menu(
    context: DockMenuContext,
    output: &str,
    x: f32,
    y: f32,
    dock: DockPosition,
    offset: f32,
    span: (f32, f32),
    cx: &mut App,
) {
    cx.global_mut::<crate::panel::PanelHost>()
        .set_dock_menu(Some(context));
    crate::panel::toggle_panel_at(
        output,
        crate::panel::PanelKind::DockMenu,
        x,
        y,
        dock,
        offset,
        span,
        cx,
    );
}

/// Under the icon: a dot for each window, up to three, or a bar for the
/// app in use. It sits outside the flow, so icons never shift.
fn window_marks(focused: bool, windows: usize) -> gpui::Div {
    let mark = || div().h(px(4.)).rounded_full();
    div()
        .absolute()
        .bottom(px(2.))
        .left(px(0.))
        .right(px(0.))
        .flex()
        .justify_center()
        .gap(px(3.))
        .map(|el| {
            if focused {
                el.child(mark().w(px(16.)).bg(rgb(crate::theme::current().accent)))
            } else {
                el.children(
                    (0..windows.min(MAX_MARKS))
                        .map(|_| mark().w(px(4.)).bg(rgb(crate::theme::current().text))),
                )
            }
        })
}

/// An app's name past the dock, centered on its icon. Beside the
/// pointer, where gpui puts a tooltip, it would cover the next icons.
struct DockTooltip {
    text: gpui::SharedString,
    shape: Shape,
    depth: f32,
    middle: f32,
}

impl Render for DockTooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (width, height) = {
            let viewport = window.viewport_size();
            (f32::from(viewport.width), f32::from(viewport.height))
        };
        let away = self.depth + design::SPACE_SM;
        let (anchor, x, y) = match self.shape.position {
            DockPosition::Bottom => (gpui::Anchor::BottomCenter, self.middle, height - away),
            DockPosition::Top => (gpui::Anchor::TopCenter, self.middle, away),
            DockPosition::Left => (gpui::Anchor::LeftCenter, away, self.middle),
            DockPosition::Right => (gpui::Anchor::RightCenter, width - away, self.middle),
        };
        // a long name beside a side dock is cut off, not put over it
        let room = if self.shape.position.is_horizontal() {
            width
        } else {
            self.shape.room()
        } - 2. * design::SPACE_SM;
        gpui::anchored()
            .anchor(anchor)
            .position(point(px(x), px(y)))
            .snap_to_window_with_margin(px(design::SPACE_XS))
            .child(
                kit::tooltip_card(self.text.clone())
                    .max_w(px(room))
                    .overflow_hidden()
                    .text_ellipsis(),
            )
    }
}

/// One dock cell: icon, window marks, click to switch windows or launch,
/// middle-click for a new window, scroll to switch, right-click for the
/// pin menu, drag to reorder. The launcher fixture is a special
/// cell: it opens the launcher panel and neither drags nor receives drops.
#[allow(clippy::too_many_arguments)]
fn dock_icon(
    entry: DockEntry,
    icons: &HashMap<String, Option<IconImage>>,
    shape: Shape,
    layout: Layout,
    // along the dock, for its tooltip
    middle: f32,
    over: bool,
    tooltips: bool,
    cx: &mut Context<DockView>,
) -> gpui::Stateful<Div> {
    let missing = entry.is_missing();
    let DockEntry {
        key,
        label,
        windows,
        focused_window,
        recent_window,
        urgent,
        pinned,
        app,
    } = entry;
    let is_fixture = key == LAUNCHER_KEY;
    let window_count = windows.len();
    let running = window_count > 0;
    let focused = focused_window.is_some();
    let icon = icons.get(&key).cloned().flatten();

    let click_windows = windows.clone();
    let click_focused = focused_window;
    let aux_app = app.clone();
    let scroll_windows = windows.clone();
    let scroll_key = key.clone();
    let menu_windows = windows.clone();
    // a window that matches no app has nothing to pin, by menu or drag
    let can_pin = app.is_some() || pinned;
    let click_app = app;
    let pin_key = key.clone();
    let pin_label = label.clone();
    let pin_pinned = pinned;
    let pin_dock = shape.position;
    let cell_size = layout.size.cell();
    let icon_size = px(layout.size.icon());
    // the item reaches the screen edge, and what it shows does not
    let depth = strip(layout.size) + shape.float();
    let group = gpui::SharedString::from(format!("dock-item-{key}"));

    let tooltip = if is_fixture {
        "Apps".to_string()
    } else if missing {
        format!("{label} (not installed)")
    } else if windows.is_empty() {
        label.clone()
    } else {
        format!(
            "{label} ({} window{})",
            windows.len(),
            if windows.len() == 1 { "" } else { "s" }
        )
    };

    let drag_payload = if is_fixture || !can_pin {
        None
    } else {
        Some(DockDrag {
            key: key.clone(),
            label: label.clone(),
            pinned,
            icon: icon.clone(),
        })
    };

    let mut cell = div()
        .id(gpui::SharedString::from(format!("dock-{key}")))
        .group(group.clone())
        .map(|el| {
            if shape.position.is_horizontal() {
                el.w(px(cell_size)).h(px(depth))
            } else {
                el.h(px(cell_size)).w(px(depth))
            }
        })
        .cursor_pointer()
        .when(tooltips, |el| {
            el.tooltip(move |_, cx| {
                cx.new(|_| DockTooltip {
                    text: tooltip.clone().into(),
                    shape,
                    depth,
                    middle,
                })
                .into()
            })
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            if is_fixture {
                crate::panel::toggle_panel_on(&this.output, crate::panel::PanelKind::Launcher, cx);
            } else if let Some(target) =
                cycle_target(&click_windows, click_focused, recent_window, 1)
            {
                focus_window(target, cx);
            } else if let Some(app) = &click_app {
                report_launch(&app.name, launch_app(app), cx);
            }
        }))
        .on_aux_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
            let gpui::ClickEvent::Mouse(mouse) = event else {
                return;
            };
            if mouse.down.button == gpui::MouseButton::Middle {
                if let Some(app) = &aux_app {
                    report_launch(&app.name, launch_new_window(app), cx);
                }
                return;
            }
            // the launcher button has the dock's own menu
            if mouse.down.button != gpui::MouseButton::Right || is_fixture {
                return;
            }
            cx.stop_propagation();
            let context = DockMenuContext {
                key: pin_key.clone(),
                label: pin_label.clone(),
                pinned: pin_pinned,
                missing,
                can_pin,
                app: aux_app.clone(),
                windows: menu_windows.clone(),
                focused: focused_window,
                shown: this.settings.read(cx).dock.shown_pins(&this.apps),
                output: Some(this.output.clone()),
            };
            let (x, y) = (f32::from(event.position().x), f32::from(event.position().y));
            // the menu hangs beside the dock at the cell; which axis it
            // centers on depends on the dock's edge. The menu opens on
            // the dock's own output.
            let span = (layout.offset, layout.length);
            open_dock_menu(context, &this.output, x, y, pin_dock, depth, span, cx);
            this.menu_open = true;
            cx.notify();
        }))
        .on_scroll(cx.listener(move |this, event: &gpui::ScrollEvent, _, cx| {
            // a crowded dock scrolls itself instead
            if layout.overflow() > 0. {
                return;
            }
            let key = scroll_key.clone();
            // down is the next window, as a click is
            let steps = -this
                .scroll
                .take(key, event.delta, Swipe::Once, Instant::now());
            if steps != 0
                && let Some(target) =
                    cycle_target(&scroll_windows, focused_window, recent_window, steps)
                && focused_window != Some(target)
            {
                focus_window(target, cx);
            }
        }));

    let mut face = from_edge(div().absolute(), shape.position, shape.float() + PADDING)
        .flex()
        .items_center()
        .justify_center()
        .size(px(cell_size))
        .rounded(px(design::RADIUS_INNER))
        .when(focused, |el| el.bg(rgb(crate::theme::current().surface)))
        .when(over, |el| {
            el.group_hover(group, |el| {
                el.bg(rgb(crate::theme::current().surface_hover))
            })
        })
        .child(
            div()
                .when(missing, |el| el.opacity(MISSING_OPACITY))
                .child(match icon {
                    _ if is_fixture => svg()
                        .path("icons/apps.svg")
                        .size(icon_size)
                        .text_color(rgb(crate::theme::current().text))
                        .into_any_element(),
                    Some(IconImage::Raster(raster)) => img(ImageSource::Render(raster))
                        .size(icon_size)
                        .into_any_element(),
                    Some(IconImage::Svg(bytes)) => {
                        svg().data(&bytes).size(icon_size).into_any_element()
                    }
                    None => svg()
                        .path("icons/dock.svg")
                        .size(icon_size)
                        .text_color(rgb(crate::theme::current().text_dim))
                        .into_any_element(),
                }),
        );

    if running {
        face = face.child(window_marks(focused, window_count));
    }
    if urgent {
        // the ring keeps it apart from the icon under it
        face = face.child(
            div()
                .absolute()
                .top(px(0.))
                .right(px(0.))
                .size(px(16.))
                .rounded_full()
                .border_2()
                .border_color(rgb(crate::theme::current().panel_bg >> 8))
                .bg(rgb(crate::theme::URGENT)),
        );
    }

    cell = cell.child(face);

    // drag to reorder, pin or unpin (fixture cells don't participate)
    if let Some(payload) = drag_payload {
        cell = cell.on_drag(payload, move |drag: &DockDrag, _, _, cx| {
            cx.new(|_| DragGhost {
                icon: drag.icon.clone(),
            })
        });
    }
    cell
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(desktop_path: &str, name: &str, exec: &str) -> AppEntry {
        AppEntry {
            id: kuma_platform::desktop::desktop_id(std::path::Path::new(desktop_path)),
            name: name.to_string(),
            generic: String::new(),
            keywords: String::new(),
            exec: exec.to_string(),
            terminal: false,
            icon: String::new(),
            desktop_path: desktop_path.to_string(),
            usage: 0,
            ..AppEntry::default()
        }
    }

    fn window(id: u64, app_id: Option<&str>, focused: bool) -> SessionWindow {
        SessionWindow {
            id,
            title: Some(format!("win-{id}")),
            app_id: app_id.map(String::from),
            workspace_id: Some(1),
            is_focused: focused,
            is_urgent: false,
            focus_timestamp: None,
        }
    }

    #[test]
    fn the_menu_offers_what_the_app_can_do() {
        let mut web = app("/x/web.desktop", "Web", "web");
        web.actions = vec![
            ("New Window".into(), "web --new".into()),
            ("New Private Window".into(), "web --private".into()),
        ];
        let context = DockMenuContext {
            key: "web".into(),
            label: "Web".into(),
            pinned: false,
            missing: false,
            can_pin: true,
            app: Some(web),
            windows: vec![1, 2],
            focused: Some(2),
            shown: Vec::new(),
            output: None,
        };
        let labels = |context: &DockMenuContext, windows: &[(u64, &str)]| -> Vec<String> {
            let windows: Vec<_> = windows.iter().map(|(id, t)| (*id, t.to_string())).collect();
            menu_items(context, &windows, None)
                .into_iter()
                .map(|item| match item {
                    MenuItem::Divider => "-".to_string(),
                    MenuItem::Row {
                        label,
                        current: true,
                        ..
                    } => format!("*{label}"),
                    MenuItem::Row { label, .. } => label,
                    MenuItem::Note(note) => note,
                })
                .collect()
        };
        // its own New window is not listed twice
        assert_eq!(
            labels(&context, &[(1, "Mail"), (2, "News")]),
            [
                "Mail",
                "*News",
                "-",
                "New window",
                "New Private Window",
                "-",
                "Pin to dock",
                "Close all windows"
            ]
        );
        assert_eq!(
            labels(
                &DockMenuContext {
                    pinned: true,
                    ..context.clone()
                },
                &[]
            ),
            ["New window", "New Private Window", "-", "Unpin from dock"]
        );
        // a window that matches no app, and a pin whose app is gone
        let unmatched = DockMenuContext {
            app: None,
            can_pin: false,
            ..context.clone()
        };
        assert_eq!(
            labels(&unmatched, &[(1, "Mail")]),
            ["Mail", "-", "Close window"]
        );
        let missing = DockMenuContext {
            app: None,
            pinned: true,
            missing: true,
            ..context
        };
        assert_eq!(labels(&missing, &[]), ["Remove from dock"]);
    }

    #[test]
    fn the_menu_chooses_the_workspace_an_app_opens_on() {
        let context = DockMenuContext {
            key: "web".into(),
            label: "Web".into(),
            pinned: true,
            missing: false,
            can_pin: true,
            app: Some(app("/x/web.desktop", "Web", "web")),
            windows: Vec::new(),
            focused: None,
            shown: Vec::new(),
            output: None,
        };
        let items = menu_items(&context, &[], Some("Any".into()));
        assert!(items.contains(&full_row(
            "Open on workspace",
            MenuAct::Workspaces,
            false,
            None,
            Some("Any".into())
        )));

        let workspace = |id, idx, name: Option<&str>| Workspace {
            id,
            idx,
            name: name.map(str::to_string),
            ..Workspace::default()
        };
        let mail = workspace(10, 1, Some("Mail"));
        let third = workspace(11, 3, None);
        let rows = |pick: Option<&WorkspacePick>| -> Vec<String> {
            workspace_items("Web", pick, &[&mail, &third])
                .into_iter()
                .map(|item| match item {
                    MenuItem::Divider => "-".into(),
                    MenuItem::Note(_) => "note".into(),
                    MenuItem::Row { label, current, .. } => {
                        format!("{}{label}", if current { "*" } else { "" })
                    }
                })
                .collect()
        };
        assert_eq!(
            rows(None),
            [
                "Open Web on",
                "*Any workspace",
                "-",
                "Mail",
                "Workspace 3",
                "-",
                "note"
            ]
        );
        assert_eq!(
            rows(Some(&WorkspacePick::Number(3))),
            [
                "Open Web on",
                "Any workspace",
                "-",
                "Mail",
                "*Workspace 3",
                "-",
                "note"
            ]
        );
        // a name on no screen here still shows what is chosen
        assert_eq!(
            rows(Some(&WorkspacePick::Name("Music".into()))),
            [
                "Open Web on",
                "Any workspace",
                "-",
                "Mail",
                "Workspace 3",
                "*Music",
                "-",
                "note"
            ]
        );
    }

    #[test]
    fn pinned_lead_the_list_even_when_not_running() {
        let apps = vec![
            app(
                "/usr/share/applications/firefox.desktop",
                "Firefox",
                "firefox",
            ),
            app(
                "/usr/share/applications/org.gnome.Nautilus.desktop",
                "Files",
                "nautilus",
            ),
        ];
        let entries = dock_entries(&apps, &[], None, &["firefox".to_string()]);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, "firefox");
        assert!(entries[0].pinned);
        assert!(!entries[0].is_running());
        assert!(entries[0].app.is_some());
    }

    #[test]
    fn a_pin_follows_its_app_and_a_missing_one_stays() {
        let apps = vec![
            // the app moved, and its file changed case
            app("/flatpak/io.github.Me.riddim.desktop", "riddim", "riddim"),
            app(
                "/usr/share/applications/kuma-term.desktop",
                "Higuma",
                "kuma-term",
            ),
        ];
        let pins = ["gone.App", "io.github.me.riddim", "kuma-term"].map(String::from);
        let raw = [
            window(1, Some("io.github.Me.riddim"), false),
            window(2, Some("gone.App"), true),
        ];
        let windows: Vec<&SessionWindow> = raw.iter().collect();
        let entries = dock_entries(&apps, &windows, Some(2), &pins);
        let keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(keys, ["gone.App", "io.github.Me.riddim", "kuma-term"]);
        let missing: Vec<bool> = entries.iter().map(DockEntry::is_missing).collect();
        assert_eq!(missing, [true, false, false]);
        // windows join their pins, even one whose app is gone
        assert_eq!(entries[1].windows, [1]);
        assert_eq!(entries[0].windows, [2]);
        // a window that matches nothing is not a missing pin
        let entries = dock_entries(&[], &windows[..1], None, &[]);
        assert!(!entries[0].is_missing());
    }

    #[test]
    fn a_window_class_names_its_app() {
        let mut web = app("/x/org.web.App.desktop", "Web", "web");
        web.wm_class = "web-browser".into();
        let other = app("/x/other.desktop", "web-browser", "other");
        let apps = [other, web];
        // the class beats a name that happens to match
        assert_eq!(match_app(&apps, "Web-Browser").unwrap().id, "org.web.App");
        // and an ID beats both
        assert_eq!(match_app(&apps, "other").unwrap().id, "other");
        // a window without a class is never an app without one
        let bare = window(1, Some(""), false);
        let entries = dock_entries(&apps, &[&bare], None, &[]);
        assert!(entries[0].app.is_none());
    }

    #[test]
    fn windows_join_entries_by_stem_then_name() {
        let apps = vec![
            app(
                "/usr/share/applications/org.gnome.Nautilus.desktop",
                "Files",
                "nautilus",
            ),
            app("/usr/share/applications/kitty.desktop", "kitty", "kitty"),
        ];
        // org.gnome.Nautilus app_id matches by desktop-file stem
        let raw_windows = [
            window(1, Some("org.gnome.Nautilus"), false),
            window(2, Some("kitty"), true),
        ];
        let windows: Vec<&SessionWindow> = raw_windows.iter().collect();
        let entries = dock_entries(&apps, &windows, Some(2), &[]);
        assert_eq!(entries.len(), 2);
        let nautilus = entries.iter().find(|e| e.label == "Files").unwrap();
        assert_eq!(nautilus.windows, vec![1]);
        let kitty = entries.iter().find(|e| e.label == "kitty").unwrap();
        assert_eq!(kitty.windows, vec![2]);
        assert_eq!(kitty.focused_window, Some(2));
    }

    #[test]
    fn one_workspace_keeps_its_own_windows() {
        let on = |id, workspace_id| SessionWindow {
            workspace_id,
            ..window(id, None, false)
        };
        let windows = [on(1, Some(10)), on(2, Some(20)), on(3, None)];
        let windows: Vec<&SessionWindow> = windows.iter().collect();
        let ids = |workspace| -> Vec<u64> {
            on_workspace(&windows, workspace)
                .iter()
                .map(|window| window.id)
                .collect()
        };
        assert_eq!(ids(None), [1, 2, 3]);
        // one nobody can place is never hidden
        assert_eq!(ids(Some(10)), [1, 3]);
    }

    #[test]
    fn unmatched_windows_group_as_raw_entries() {
        let raw_windows = [
            window(3, Some("mystery"), false),
            window(4, Some("mystery"), false),
            window(5, None, false),
        ];
        let windows: Vec<&SessionWindow> = raw_windows.iter().collect();
        let entries = dock_entries(&[], &windows, None, &[]);
        assert_eq!(entries.len(), 2);
        let mystery = entries.iter().find(|e| e.key == "mystery").unwrap();
        assert_eq!(mystery.windows, vec![3, 4]);
        assert!(mystery.app.is_none());
        // no app_id at all: one bucket
        let unnamed = entries.iter().find(|e| e.key == "window").unwrap();
        assert_eq!(unnamed.windows, vec![5]);
    }

    #[test]
    fn click_cycles_through_an_apps_windows() {
        let windows = vec![10, 11, 12];
        // from another app: the window used last, or the first
        assert_eq!(cycle_target(&windows, None, Some(11), 1), Some(11));
        assert_eq!(cycle_target(&windows, None, Some(11), -1), Some(11));
        assert_eq!(cycle_target(&windows, None, None, 1), Some(10));
        assert_eq!(cycle_target(&windows, Some(10), Some(10), 1), Some(11));
        assert_eq!(cycle_target(&windows, Some(12), Some(12), 1), Some(10)); // wraps
        assert_eq!(cycle_target(&windows, Some(10), Some(10), -1), Some(12));
        assert_eq!(cycle_target(&windows, Some(10), Some(10), -5), Some(11));
        assert_eq!(cycle_target(&[], None, None, 1), None);
        // focused window not in the list: fall back to first
        assert_eq!(cycle_target(&windows, Some(99), None, 1), Some(10));
    }

    #[test]
    fn unmatched_app_ids_ask_for_a_rescan() {
        let apps = vec![app("/usr/share/applications/foo.desktop", "Foo", "foo")];
        let ids = |windows: Vec<SessionWindow>| -> Vec<Option<String>> {
            windows.into_iter().map(|w| w.app_id).collect()
        };
        let collect = |windows: &[Option<String>]| {
            unmatched_app_ids(&apps, windows.iter().map(|id| id.as_deref()))
        };
        let none = ids(vec![]);
        assert!(collect(&none).is_empty());

        // matched by stem, and by name case-insensitively
        let matched = ids(vec![
            window(1, Some("foo"), false),
            window(2, Some("FOO"), false),
        ]);
        assert!(collect(&matched).is_empty());

        // an app_id matching nothing: the rescan trigger
        let unmatched = ids(vec![window(3, Some("spotify"), false)]);
        assert_eq!(collect(&unmatched), vec!["spotify".to_string()]);

        // a missing app_id (a bare surface) never matches and never triggers
        let nameless = ids(vec![window(4, None, false)]);
        assert!(collect(&nameless).is_empty());
    }
}

//! The app dock: pinned favorites plus running windows, its own layer-shell
//! surface at a screen edge. Click cycles an app's windows (or focuses its
//! first), right-click pins/unpins, and the surface syncs with the dock
//! settings (enable/disable and position) live.

use kuma_platform::design;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Bounds, Context, Div, DisplayId, Entity, ImageSource, Render,
    Window, WindowHandle, WindowOptions, div, img,
    layer_shell::{Anchor, Layer},
    point,
    prelude::*,
    px, rgb, rgba, size, svg,
};

use crate::imaging::IconImage;
use crate::launcher::{
    AppEntry, launch_action, launch_app, launch_new_window, load_apps_by_id,
};
use crate::panel_kit as kit;
use crate::scroll::{ScrollSteps, Swipe};
use crate::surfaces::display_key;
use crate::session::{SessionState, SessionWindow};
use crate::settings::{DockPosition, Settings, pin_index};

/// Icon cell and gutter: the dock's size language.
const CELL: f32 = 48.;
const GAP: f32 = 8.;
const PADDING: f32 = 8.;

/// Dock icons decode at twice the painted size for hidpi screens.
const ICON_RESOLVE_SIZE: u32 = 64;
/// The window's fixed axis (64 = 48 + 2×8 padding).
const STRIP: f32 = CELL + 2. * PADDING;

/// The most windows an app's marks count.
const MAX_MARKS: usize = 3;

/// How much of a missing app's icon shows.
const MISSING_OPACITY: f32 = 0.35;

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
    icon: Option<IconImage>,
}

/// What follows the cursor during a dock drag: the app's icon and label.
struct DragGhost {
    label: String,
    icon: Option<IconImage>,
}

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgba(crate::theme::current().panel_bg))
            .border_1()
            .border_color(rgb(crate::theme::current().divider))
            .child(match &self.icon {
                Some(IconImage::Raster(raster)) => img(ImageSource::Render(raster.clone()))
                    .size(px(24.))
                    .into_any_element(),
                Some(IconImage::Svg(bytes)) => svg().data(bytes).size(px(24.)).into_any_element(),
                None => svg()
                    .path("icons/dock.svg")
                    .size(px(24.))
                    .text_color(rgb(crate::theme::current().text_dim))
                    .into_any_element(),
            })
            .child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text))
                    .child(self.label.clone()),
            )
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
        Some(at) => windows[(at as i64 + i64::from(steps)).rem_euclid(windows.len() as i64) as usize],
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
            Some(app) => (
                app.id.clone(),
                app.name.clone(),
                Some(app.clone()),
            ),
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

/// An app by its desktop ID: the exact one first, then in any case.
fn find_by_id<'a>(apps: &'a [AppEntry], id: &str) -> Option<&'a AppEntry> {
    apps.iter()
        .find(|app| app.id == id)
        .or_else(|| apps.iter().find(|app| app.id.eq_ignore_ascii_case(id)))
}

/// app_id → desktop entry: the desktop ID first, then the class the
/// entry says its windows use, and the name as the last resort.
fn match_app<'a>(apps: &'a [AppEntry], app_id: &str) -> Option<&'a AppEntry> {
    find_by_id(apps, app_id)
        .or_else(|| apps.iter().find(|app| app.wm_class.eq_ignore_ascii_case(app_id)))
        .or_else(|| apps.iter().find(|app| app.name.eq_ignore_ascii_case(app_id)))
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
pub fn dock_window_options(position: DockPosition, display_id: DisplayId) -> WindowOptions {
    let (anchor, width, height) = match position {
        DockPosition::Bottom => (Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT, 0., STRIP),
        DockPosition::Top => (Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, 0., STRIP),
        DockPosition::Left => (Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM, STRIP, 0.),
        DockPosition::Right => (Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM, STRIP, 0.),
    };
    crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-shell-dock".into(),
        app_id: "kuma-shell-dock".into(),
        layer: Layer::Top,
        exclusive_zone: Some(px(STRIP)),
        anchor,
        size: size(px(width), px(height)),
        display_id: Some(display_id),
        ..Default::default()
    })
}

/// Owns the dock's windows' lifecycle: one per output (keyed by the
/// compositor's output name, the surfaces map's own key), opened iff
/// enabled, recreated when the position changes (a layer surface's
/// anchor is fixed at creation).
pub struct DockHost {
    windows: HashMap<String, WindowHandle<DockView>>,
    position: DockPosition,
}

impl DockHost {
    fn sync(
        &mut self,
        niri: &Entity<SessionState>,
        settings: &Entity<Settings>,
        cx: &mut Context<Self>,
    ) {
        let (enabled, position) = {
            let settings = settings.read(cx);
            (settings.dock.enabled, settings.dock.position)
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
        // a position change invalidates every surface (anchors are fixed
        // at creation): close them all and reopen on the new edge
        if self.position != position {
            self.close(cx);
        }
        // prune: dead handles (the output went away and the compositor
        // closed the surface) and outputs no longer in the truth
        let mut live = HashMap::new();
        for (name, window) in std::mem::take(&mut self.windows) {
            let alive = window.update(cx, |_, _, _| {}).is_ok();
            let gone = !displays.iter().any(|(key, _)| *key == name);
            if alive && gone {
                if let Err(err) = window.update(cx, |_, window, _| window.remove_window()) {
                    log::error!("closing dock window on the lost output {name} failed: {err:#}");
                }
            }
            if alive && !gone {
                live.insert(name, window);
            }
        }
        self.windows = live;
        self.position = position;
        for (name, display_id) in displays {
            if self.windows.contains_key(&name) {
                continue;
            }
            log::info!("dock: opening window on {name} at {position:?}");
            let niri = niri.clone();
            let settings = settings.clone();
            match cx.open_window(dock_window_options(position, display_id), |_, cx| {
                cx.new(|cx| DockView::new(name.clone(), niri, settings, cx))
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
            position: DockPosition::default(),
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
    let _ = host.update(cx, |host, cx| {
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
    /// The card's last-known rect (offset along the stretch axis, length):
    /// gates the input region update.
    applied_card: Option<(f32, f32)>,
    /// A menu was opened here: no tooltip until the pointer is back
    /// from it, or it would cover the menu.
    menu_open: bool,
    /// The scroll over the dock so far, by the app's key.
    scroll: ScrollSteps<String>,
}

/// Resolve a batch of (desktop ID, icon-name) pairs through the image
/// registry: stable Arcs, one atlas tile per icon, shared with every other
/// resolver of the same name (ADR-0016).
fn decode_icons(keys: Vec<(String, String)>) -> Vec<(String, Option<IconImage>)> {
    keys.into_iter()
        .map(|(id, icon)| {
            let icon = crate::imaging::resolve(&icon, ICON_RESOLVE_SIZE)
                .map(|shared| shared.clone_shared());
            (id, icon)
        })
        .collect()
}

impl DockView {
    pub fn new(
        output: String,
        niri: Entity<SessionState>,
        settings: Entity<Settings>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&niri, |_, _, cx| cx.notify()).detach();
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        // before the first scan, so it can't miss an install
        let changes = crate::app_watch::changes(cx);
        cx.observe(&changes, |this, _, cx| this.scan_apps(cx)).detach();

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
            let decoded = cx.background_spawn(async move { decode_icons(icon_keys) }).await;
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
            applied_card: None,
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
        cx.spawn(async move |this, cx| {
            let apps = cx.background_spawn(async move { load_apps_by_id() }).await;
            let keys: Vec<(String, String)> = apps
                .iter()
                .map(|app| (app.id.clone(), app.icon.clone()))
                .collect();
            let decoded = cx.background_spawn(async move { decode_icons(keys) }).await;
            let _ = this.update(cx, |this, cx| {
                let live: std::collections::HashSet<&str> = apps
                    .iter()
                    .map(|app| app.id.as_str())
                    .collect();
                this.icons
                    .retain(|key, _| live.contains(key.as_str()));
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
        let position = settings.dock.position;
        let pinned = settings.dock.shown_pins(&self.apps);

        let niri = self.niri.read(cx);
        let windows = niri.windows();
        let focused = niri.focused_window().map(|window| window.id);

        let mut entries = if self.scanned {
            dock_entries(&self.apps, &windows, focused, &pinned)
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
        let count = entries.len() + 1; // the launcher fixture leads, always
        let mut all_entries = vec![launcher_entry()];
        all_entries.extend(entries);

        // a window matching no entry means an app may have installed after
        // the startup scan: rescan so its entry grows icon, label, and menu
        // (checked after the entries build: the rescan needs cx mutably,
        // and the entries above are already owned). The rescan gives up
        // after a few fruitless rounds for an unchanged unmatched set:
        // without the cap, one bare-terminal window costs a full
        // applications-dir walk every 5 seconds for the session's life
        let unmatched =
            unmatched_app_ids(&self.apps, windows.iter().map(|w| w.app_id.as_deref()));
        if unmatched != self.last_unmatched {
            self.fruitless_scans = 0;
            self.last_unmatched = unmatched.clone();
        }
        if !unmatched.is_empty() && self.fruitless_scans < APP_SCAN_GIVE_UP {
            self.rescan_apps(cx);
        }

        // the card is centered on the stretched strip; window coordinates
        // along the stretch axis are screen coordinates
        let length =
            (count as f32 * CELL + count.saturating_sub(1) as f32 * GAP + 2. * PADDING).max(16.);
        let viewport = window.viewport_size();
        let card_offset = if position.is_horizontal() {
            ((viewport.width - px(length)) / 2.).max(px(0.))
        } else {
            ((viewport.height - px(length)) / 2.).max(px(0.))
        };
        let card = (f32::from(card_offset), length);
        if self.applied_card != Some(card) && viewport.width > px(0.) {
            // only the card takes input; the transparent stretch passes clicks
            window.set_input_region(Some(&[if position.is_horizontal() {
                Bounds {
                    origin: point(card_offset, px(0.)),
                    size: size(px(length), px(STRIP)),
                }
            } else {
                Bounds {
                    origin: point(px(0.), card_offset),
                    size: size(px(STRIP), px(length)),
                }
            }]));
            self.applied_card = Some(card);
        }

        let horizontal = position.is_horizontal();

        let menu_open = self.menu_open;
        let back = cx.listener(|this, _: &gpui::MouseMoveEvent, _, cx| {
            if this.menu_open && !crate::panel::is_open(&crate::panel::PanelKind::DockMenu, cx) {
                this.menu_open = false;
                cx.notify();
            }
        });
        div().id("dock").size_full().relative().on_mouse_move(back).child(
            div()
                .absolute()
                .when(horizontal, |el| {
                    el.top(px(0.)).left(card_offset).w(px(length)).h(px(STRIP))
                })
                .when(!horizontal, |el| {
                    el.top(card_offset).left(px(0.)).w(px(STRIP)).h(px(length))
                })
                .flex()
                .when(horizontal, |el| el.flex_row())
                .when(!horizontal, |el| el.flex_col())
                .items_center()
                .gap(px(GAP))
                .p(px(PADDING))
                .rounded_xl()
                .bg(rgba(crate::theme::current().panel_bg))
                .border_1()
                .border_color(rgb(crate::theme::current().divider))
                .overflow_hidden()
                .children(
                    all_entries
                        .into_iter()
                        .map(|entry| dock_icon(entry, &self.icons, position, !menu_open, cx)),
                ),
        )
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
}

#[derive(Clone, Debug, PartialEq)]
enum MenuItem {
    Divider,
    Row { label: String, current: bool, act: MenuAct },
}

/// A dock menu's rows: the open windows, what the app can open, then
/// what changes the dock or closes windows. `windows` is each open
/// window's ID and title.
fn menu_items(context: &DockMenuContext, windows: &[(u64, String)]) -> Vec<MenuItem> {
    let row = |label: &str, act| MenuItem::Row { label: label.to_string(), current: false, act };
    let open = windows
        .iter()
        .map(|(id, title)| MenuItem::Row {
            label: title.clone(),
            current: context.focused == Some(*id),
            act: MenuAct::Focus(*id),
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

/// The right-click menu on a dock cell, beside the dock at the pointer.
/// It fits its rows, and joins the dock where there is room.
pub struct DockMenuView {
    settings: Entity<Settings>,
    session: Entity<SessionState>,
    context: Option<DockMenuContext>,
    geometry: crate::panel::PanelGeometry,
    /// The measured height of the rows.
    height: f32,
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
        Self { settings, session, context, height: geometry.height, geometry }
    }

    fn act(&self, act: &MenuAct, cx: &mut App) {
        let Some(context) = &self.context else {
            return;
        };
        let launched = match (act, &context.app) {
            (MenuAct::NewWindow, Some(app)) => launch_new_window(app),
            (MenuAct::Shortcut(exec), Some(app)) => launch_action(app, exec),
            _ => Ok(()),
        };
        if let Err(err) = launched {
            log::error!("launching {} failed: {err:#}", context.label);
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
                (title, menu_items(context, &windows))
            }
            None => (String::new(), Vec::new()),
        };

        // the widest line decides, and only window rows can have a mark
        let mut text = kit::text_width(&title, design::TEXT_SMALL, window);
        for item in &items {
            if let MenuItem::Row { label, current, .. } = item {
                let mark = if *current { CURRENT_MARK + design::SPACE_SM } else { 0. };
                text = text.max(kit::text_width(label, design::TEXT_BODY, window) + mark);
            }
        }
        let body = (text.ceil() + 2. * (design::SPACE_MD + kit::MENU_PADDING))
            .clamp(MENU_MIN_WIDTH, MENU_MAX_WIDTH);
        let coves = 2. * self.geometry.cove;
        let horizontal = self.settings.read(cx).dock.position.is_horizontal();
        self.geometry.width = if horizontal { body + coves } else { body };
        self.geometry.height = if horizontal { self.height } else { self.height + coves };

        let rows: Vec<gpui::AnyElement> = items
            .into_iter()
            .enumerate()
            .map(|(index, item)| match item {
                MenuItem::Divider => kit::menu_divider().into_any_element(),
                MenuItem::Row { label, current, act } => {
                    kit::menu_row(format!("dock-menu-{index}"), label)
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
                        .into_any_element()
                }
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
            .child(
                div()
                    .flex_none()
                    .px(px(design::SPACE_MD))
                    .py(px(design::SPACE_XS))
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text_dim))
                    .truncate()
                    .child(title),
            )
            .children(rows);
        let view = cx.weak_entity();
        let measured = crate::panel::MeasureHeight::new(content, move |height, _, cx| {
            let _ = view.update(cx, |this, cx| {
                if (this.height - height).abs() > 0.5 {
                    this.height = height;
                    cx.notify();
                }
            });
        });
        crate::panel::chrome(self.geometry, window, cx, measured)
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
        STRIP,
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
                el.children((0..windows.min(MAX_MARKS)).map(|_| {
                    mark().w(px(4.)).bg(rgb(crate::theme::current().text))
                }))
            }
        })
}

/// One dock cell: icon, window marks, click to switch windows or launch,
/// middle-click for a new window, scroll to switch, right-click for the
/// pin menu, drag to reorder. The launcher fixture is a special
/// cell: it opens the launcher panel and neither drags nor receives drops.
fn dock_icon(
    entry: DockEntry,
    icons: &HashMap<String, Option<IconImage>>,
    dock: DockPosition,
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
    let pin_dock = dock;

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
            icon: icon.clone(),
        })
    };

    let mut cell = div()
        .id(gpui::SharedString::from(format!("dock-{key}")))
        .relative()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .size(px(CELL))
        .rounded_xl()
        .cursor_pointer()
        .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
        .when(focused, |el| el.bg(rgb(crate::theme::current().surface)))
        .when(tooltips, |el| el.tooltip(kit::text_tooltip(tooltip.into())))
        .on_click(cx.listener(move |this, _, _, cx| {
            if is_fixture {
                crate::panel::toggle_panel_on(&this.output, crate::panel::PanelKind::Launcher, cx);
            } else if let Some(target) =
                cycle_target(&click_windows, click_focused, recent_window, 1)
            {
                focus_window(target, cx);
            } else if let Some(app) = &click_app
                && let Err(err) = launch_app(app)
            {
                log::error!("launching {} failed: {err:#}", app.name);
            }
        }))
        .on_aux_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
            let gpui::ClickEvent::Mouse(mouse) = event else {
                return;
            };
            if mouse.down.button == gpui::MouseButton::Middle {
                if let Some(app) = &aux_app
                    && let Err(err) = launch_new_window(app)
                {
                    log::error!("launching {} failed: {err:#}", app.name);
                }
                return;
            }
            if mouse.down.button != gpui::MouseButton::Right || is_fixture {
                return;
            }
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
            };
            let (x, y) = (f32::from(event.position().x), f32::from(event.position().y));
            // the menu hangs beside the dock at the cell; which axis it
            // centers on depends on the dock's edge. The menu opens on
            // the dock's own output.
            let span = this.applied_card.unwrap_or_default();
            open_dock_menu(context, &this.output, x, y, pin_dock, span, cx);
            this.menu_open = true;
            cx.notify();
        }))
        .on_scroll_wheel(cx.listener(move |this, event: &gpui::ScrollWheelEvent, _, cx| {
            let key = scroll_key.clone();
            // down is the next window, as a click is
            let steps = -this.scroll.take(key, event.delta, Swipe::Once, Instant::now());
            if steps != 0
                && let Some(target) =
                    cycle_target(&scroll_windows, focused_window, recent_window, steps)
                && focused_window != Some(target)
            {
                focus_window(target, cx);
            }
        }))
        .child(div().when(missing, |el| el.opacity(MISSING_OPACITY)).child(match icon {
            _ if is_fixture => svg()
                .path("icons/apps.svg")
                .size(px(32.))
                .text_color(rgb(crate::theme::current().text))
                .into_any_element(),
            Some(IconImage::Raster(raster)) => img(ImageSource::Render(raster))
                .size(px(32.))
                .into_any_element(),
            Some(IconImage::Svg(bytes)) => svg().data(&bytes).size(px(32.)).into_any_element(),
            None => svg()
                .path("icons/dock.svg")
                .size(px(32.))
                .text_color(rgb(crate::theme::current().text_dim))
                .into_any_element(),
        }));

    if running {
        cell = cell.child(window_marks(focused, window_count));
    }
    if urgent {
        // the ring keeps it apart from the icon under it
        cell = cell.child(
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

    // drag to reorder (fixture cells don't participate)
    if let Some(payload) = drag_payload {
        cell = cell
            .on_drag(payload, move |drag: &DockDrag, _, _, cx| {
                cx.new(|_| DragGhost {
                    label: drag.label.clone(),
                    icon: drag.icon.clone(),
                })
            })
            .on_drop::<DockDrag>(cx.listener({
                let drop_key = key.clone();
                move |this, drag: &DockDrag, _, cx| {
                    let shown = this.settings.read(cx).dock.shown_pins(&this.apps);
                    this.settings.update(cx, |settings, cx| {
                        // dropped on a pin, the app takes its place
                        let Some(target) = pin_index(&shown, &drop_key) else {
                            return;
                        };
                        let from = pin_index(&shown, &drag.key);
                        let after = from.is_some_and(|from| from < target);
                        settings.dock_place(&drag.key, target + usize::from(after), &shown, cx);
                    });
                }
            }));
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
        };
        let labels = |context: &DockMenuContext, windows: &[(u64, &str)]| -> Vec<String> {
            let windows: Vec<_> = windows.iter().map(|(id, t)| (*id, t.to_string())).collect();
            menu_items(context, &windows)
                .into_iter()
                .map(|item| match item {
                    MenuItem::Divider => "-".to_string(),
                    MenuItem::Row { label, current: true, .. } => format!("*{label}"),
                    MenuItem::Row { label, .. } => label,
                })
                .collect()
        };
        // its own New window is not listed twice
        assert_eq!(
            labels(&context, &[(1, "Mail"), (2, "News")]),
            ["Mail", "*News", "-", "New window", "New Private Window", "-", "Pin to dock", "Close all windows"]
        );
        assert_eq!(
            labels(&DockMenuContext { pinned: true, ..context.clone() }, &[]),
            ["New window", "New Private Window", "-", "Unpin from dock"]
        );
        // a window that matches no app, and a pin whose app is gone
        let unmatched = DockMenuContext { app: None, can_pin: false, ..context.clone() };
        assert_eq!(labels(&unmatched, &[(1, "Mail")]), ["Mail", "-", "Close window"]);
        let missing = DockMenuContext { app: None, pinned: true, missing: true, ..context };
        assert_eq!(labels(&missing, &[]), ["Remove from dock"]);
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
        let entries = dock_entries(
            &apps,
            &[],
            None,
            &["firefox".to_string()],
        );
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
            app("/usr/share/applications/kuma-term.desktop", "Higuma", "kuma-term"),
        ];
        let pins = ["gone.App", "io.github.me.riddim", "kuma-term"].map(String::from);
        let raw = [window(1, Some("io.github.Me.riddim"), false), window(2, Some("gone.App"), true)];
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
        let raw_windows = vec![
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
    fn unmatched_windows_group_as_raw_entries() {
        let raw_windows = vec![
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
        let collect =
            |windows: &[Option<String>]| unmatched_app_ids(&apps, windows.iter().map(|id| id.as_deref()));
        let none = ids(vec![]);
        assert!(collect(&none).is_empty());

        // matched by stem, and by name case-insensitively
        let matched = ids(vec![window(1, Some("foo"), false), window(2, Some("FOO"), false)]);
        assert!(collect(&matched).is_empty());

        // an app_id matching nothing: the rescan trigger
        let unmatched = ids(vec![window(3, Some("spotify"), false)]);
        assert_eq!(collect(&unmatched), vec!["spotify".to_string()]);

        // a missing app_id (a bare surface) never matches and never triggers
        let nameless = ids(vec![window(4, None, false)]);
        assert!(collect(&nameless).is_empty());
    }
}

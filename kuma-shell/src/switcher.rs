//! The app switcher (#198): kumaUI's own Alt+Tab. Alt+Tab steps
//! through apps, most recent first, and Alt+` through the selected
//! app's windows; letting go of Alt switches, Q closes the selected
//! window, and Escape leaves everything as it was.
//!
//! niri's own switcher is turned off and the keys bound to
//! `kuma-shell msg switcher …` in `local.kdl` (see `displays.rs`), so
//! each press arrives here as a [`Step`]. The card is a full-screen
//! overlay with the keyboard, so it sees Alt come up. A quick tap can
//! end before the card has the keyboard: the card then finds Alt
//! already up and switches straight away.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight, Global,
    ImageSource, KeyDownEvent, ModifiersChangedEvent, Render, Window, WindowHandle, div, img,
    layer_shell::KeyboardInteractivity, prelude::*, px, rgb, rgba, svg,
};
use kuma_platform::design::{RADIUS_INNER, RADIUS_SURFACE, TEXT_BODY, TEXT_SMALL};

use crate::imaging::IconImage;
use crate::launcher::AppEntry;
use crate::session::{SessionState, SessionWindow};

/// One press of a switcher key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Alt+Tab: the next app.
    Next,
    /// Alt+Shift+Tab: the previous app.
    Back,
    /// Alt+`: the next window of the selected app.
    Windows,
}

impl Step {
    pub fn name(self) -> &'static str {
        match self {
            Step::Next => "Next",
            Step::Back => "Back",
            Step::Windows => "Windows",
        }
    }

    /// The step a `kuma-shell msg switcher` argument names: `next`,
    /// `previous` or `windows`. `back`, the older spelling, keeps
    /// working until 2.0, and the shell still writes it into niri's
    /// local.kdl, so going back to 0.19 keeps Alt+Shift+Tab (#222).
    pub fn named(name: &str) -> Option<Step> {
        if name.eq_ignore_ascii_case("previous") {
            return Some(Step::Back);
        }
        [Step::Next, Step::Back, Step::Windows]
            .into_iter()
            .find(|step| step.name().eq_ignore_ascii_case(name))
    }
}

/// One window as the switcher lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: u64,
    pub title: String,
    pub place: String,
    pub used: Option<Instant>,
}

/// An app and its windows, most recent first.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// What groups windows: the desktop entry, else the raw app id,
    /// else the window alone.
    pub key: String,
    pub name: String,
    /// The desktop entry's id, for its icon; None for a window no entry
    /// claims.
    pub app: Option<String>,
    pub windows: Vec<Item>,
}

/// Where a window is, in words: "Workspace 2", and on a computer with
/// more than one screen, which screen.
fn place(session: &SessionState, window: &SessionWindow) -> String {
    let Some(workspace) = window.workspace_id.and_then(|id| session.workspace(id)) else {
        return String::new();
    };
    let mut text = match &workspace.name {
        Some(name) => name.clone(),
        None => format!("Workspace {}", workspace.idx),
    };
    if session.output_count() > 1
        && let Some(output) = &workspace.output
    {
        if session.focused_output() == Some(output.as_str()) {
            text.push_str(", this screen");
        } else {
            text.push_str(&format!(" on {output}"));
        }
    }
    text
}

/// The session's windows grouped by app, the most recently used app
/// first and each app's windows likewise.
pub fn groups(session: &SessionState, apps: &[AppEntry]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut windows: Vec<&SessionWindow> = session.windows();
    windows.sort_by_key(|window| std::cmp::Reverse((session.focus_rank(window.id), window.id)));
    for window in windows {
        let entry = window
            .app_id
            .as_deref()
            .and_then(|app_id| crate::dock::match_app(apps, app_id));
        let key = entry
            .map(|entry| entry.id.clone())
            .or_else(|| window.app_id.clone())
            .unwrap_or_else(|| format!("window-{}", window.id));
        let title = window
            .title
            .clone()
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| "Untitled window".into());
        let item = Item {
            id: window.id,
            title: title.clone(),
            place: place(session, window),
            used: session.focused_at(window.id),
        };
        // windows come newest first, so an app's place is its newest
        match groups.iter_mut().find(|group| group.key == key) {
            Some(group) => group.windows.push(item),
            None => groups.push(Group {
                name: entry
                    .map(|entry| entry.name.clone())
                    .or_else(|| window.app_id.clone())
                    .unwrap_or(title),
                app: entry.map(|entry| entry.id.clone()),
                key,
                windows: vec![item],
            }),
        }
    }
    groups
}

/// The switcher's position: the app, and the window within it.
#[derive(Clone, Debug, PartialEq)]
pub struct Switch {
    pub groups: Vec<Group>,
    pub app: usize,
    pub window: usize,
    /// Alt+` was pressed: the selected app's windows are listed.
    pub listing: bool,
}

impl Switch {
    /// Where the first press lands: Alt+Tab on the app used before
    /// this one, Alt+Shift+Tab on the oldest, Alt+` on this app's
    /// window used before this one.
    pub fn start(groups: Vec<Group>, step: Step) -> Option<Switch> {
        if groups.is_empty() {
            return None;
        }
        let mut switch = Switch {
            groups,
            app: 0,
            window: 0,
            listing: false,
        };
        match step {
            Step::Next => switch.app = usize::from(switch.groups.len() > 1),
            Step::Back => switch.app = switch.groups.len() - 1,
            Step::Windows => {
                switch.listing = true;
                switch.window = usize::from(switch.groups[0].windows.len() > 1);
            }
        }
        Some(switch)
    }

    pub fn step(&mut self, step: Step) {
        let apps = self.groups.len();
        match step {
            Step::Next => {
                self.app = (self.app + 1) % apps;
                self.window = 0;
                self.listing = false;
            }
            Step::Back => {
                self.app = (self.app + apps - 1) % apps;
                self.window = 0;
                self.listing = false;
            }
            Step::Windows => {
                let windows = self.groups[self.app].windows.len();
                if self.listing {
                    self.window = (self.window + 1) % windows;
                } else {
                    self.listing = true;
                    // the first press lists them, already on the next
                    // one when the app is the one in use
                    self.window = usize::from(self.app == 0 && windows > 1);
                }
            }
        }
    }

    /// Up and down in the window list.
    pub fn window_back(&mut self) {
        let windows = self.groups[self.app].windows.len();
        self.listing = true;
        self.window = (self.window + windows - 1) % windows;
    }

    /// The window a switch goes to.
    pub fn target(&self) -> u64 {
        self.groups[self.app].windows[self.window].id
    }

    /// Take a closed window out. False when nothing is left to switch to.
    pub fn remove(&mut self, id: u64) -> bool {
        for group in &mut self.groups {
            group.windows.retain(|item| item.id != id);
        }
        let had = self.app;
        let mut ix = 0;
        self.groups.retain(|group| {
            let keep = !group.windows.is_empty();
            if !keep && ix < had {
                self.app = self.app.saturating_sub(1);
            }
            ix += 1;
            keep
        });
        if self.groups.is_empty() {
            return false;
        }
        self.app = self.app.min(self.groups.len() - 1);
        self.window = self.window.min(self.groups[self.app].windows.len() - 1);
        true
    }
}

/// For an app with more than one window: which one is selected ("1 of
/// 2 windows") and what the key shows ("both", "all 3").
pub fn count_hint(window: usize, windows: usize) -> Option<(String, String)> {
    (windows > 1).then(|| {
        let all = if windows == 2 {
            "both".to_string()
        } else {
            format!("all {windows}")
        };
        (format!("{} of {windows} windows", window + 1), all)
    })
}

// ---- the host: what the keys reach ----

/// The switcher's state for the session: the apps and their icons, and
/// the open card, if any.
pub struct SwitcherHost {
    session: Entity<SessionState>,
    apps: Vec<AppEntry>,
    icons: HashMap<String, Option<IconImage>>,
    switch: Option<Switch>,
    window: Option<WindowHandle<SwitcherView>>,
}

struct SwitcherGlobal(Entity<SwitcherHost>);
impl Global for SwitcherGlobal {}

/// Icons are drawn at 64 logical pixels; decoded at twice that, so they
/// stay sharp on a scaled screen.
const ICON_PIXELS: u32 = 128;

/// Start the switcher for the session: read the apps now and whenever
/// they change.
pub fn init(session: Entity<SessionState>, cx: &mut App) {
    let host = cx.new(|_| SwitcherHost {
        session,
        apps: Vec::new(),
        icons: HashMap::new(),
        switch: None,
        window: None,
    });
    cx.set_global(SwitcherGlobal(host.clone()));
    scan(&host, cx);
    let changes = crate::app_watch::changes(cx);
    let weak = host.downgrade();
    cx.observe(&changes, move |_, cx| {
        if let Some(host) = weak.upgrade() {
            scan(&host, cx);
        }
    })
    .detach();
}

fn scan(host: &Entity<SwitcherHost>, cx: &mut App) {
    let host = host.downgrade();
    cx.spawn(async move |cx| {
        let apps = cx
            .background_spawn(async { crate::launcher::load_apps_by_id() })
            .await;
        let _ = host.update(cx, |host, _| {
            host.apps = apps;
            // icons are decoded on demand, for the apps that are open
            host.icons.clear();
        });
    })
    .detach();
}

/// Decode the icons of the apps on the card that are not decoded yet.
fn load_icons(host: &Entity<SwitcherHost>, cx: &mut App) {
    let wanted: Vec<(String, String)> = {
        let state = host.read(cx);
        let Some(switch) = &state.switch else { return };
        switch
            .groups
            .iter()
            .filter_map(|group| group.app.clone())
            .filter(|id| !state.icons.contains_key(id))
            .filter_map(|id| {
                let entry = state.apps.iter().find(|app| app.id == id)?;
                Some((id, entry.icon.clone()))
            })
            .collect()
    };
    if wanted.is_empty() {
        return;
    }
    let host = host.downgrade();
    cx.spawn(async move |cx| {
        let decoded = cx
            .background_spawn(async move { crate::dock::decode_icons(wanted, ICON_PIXELS) })
            .await;
        let _ = host.update(cx, |host, cx| {
            host.icons.extend(decoded);
            cx.notify();
        });
    })
    .detach();
}

fn host(cx: &App) -> Option<Entity<SwitcherHost>> {
    cx.try_global::<SwitcherGlobal>()
        .map(|global| global.0.clone())
}

fn is_open(host: &Entity<SwitcherHost>, cx: &mut App) -> bool {
    host.read(cx)
        .window
        .is_some_and(|window| window.update(cx, |_, _, _| ()).is_ok())
}

/// A switcher key was pressed.
pub fn step(step: Step, cx: &mut App) {
    // window titles never show on a locked screen, whatever holds the
    // lock (panels follow the same rule)
    if crate::surfaces::locked(cx) {
        return;
    }
    let Some(host) = host(cx) else { return };
    if is_open(&host, cx) {
        host.update(cx, |host, cx| {
            if let Some(switch) = &mut host.switch {
                switch.step(step);
            }
            cx.notify();
        });
        return;
    }
    let groups = {
        let state = host.read(cx);
        groups(state.session.read(cx), &state.apps)
    };
    let Some(switch) = Switch::start(groups, step) else {
        return;
    };
    host.update(cx, |host, _| host.switch = Some(switch));
    load_icons(&host, cx);
    // the screen in use, where the keys were pressed
    let output = host
        .read(cx)
        .session
        .read(cx)
        .focused_output()
        .map(str::to_string);
    let displays = cx.displays();
    let display = displays
        .iter()
        .find(|display| Some(crate::surfaces::display_key(display)) == output)
        .or(displays.first())
        .map(|display| display.id());
    let options = crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-switcher".into(),
        app_id: "kuma-shell-switcher".into(),
        keyboard: KeyboardInteractivity::Exclusive,
        display_id: display,
        ..Default::default()
    });
    let view_host = host.clone();
    match cx.open_window_sync(options, |window, cx| {
        cx.new(|cx| SwitcherView::new(view_host, window, cx))
    }) {
        Ok(window) => host.update(cx, |host, _| host.window = Some(window)),
        Err(err) => {
            log::error!("switcher: could not open: {err:#}");
            host.update(cx, |host, _| host.switch = None);
        }
    }
}

/// Close the card, and switch to the selected window when asked. It
/// runs after the current update: the card's own keys call it while
/// its window is being updated, and closing it then would panic.
fn finish(host: &Entity<SwitcherHost>, switch_to: bool, cx: &mut App) {
    let host = host.clone();
    cx.defer(move |cx| finish_now(&host, switch_to, cx));
}

fn finish_now(host: &Entity<SwitcherHost>, switch_to: bool, cx: &mut App) {
    if host.read(cx).switch.is_none() {
        return;
    }
    let (window, switch) = host.update(cx, |host, _| (host.window.take(), host.switch.take()));
    if let Some(window) = window {
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
    let Some(target) = switch.filter(|_| switch_to).map(|switch| switch.target()) else {
        return;
    };
    cx.background_spawn(async move {
        if let Err(err) = crate::session::focus_window(target) {
            log::warn!("switcher: could not focus window {target}: {err:#}");
        }
    })
    .detach();
}

/// Q: close the selected window and stay open on what is left.
fn close_selected(host: &Entity<SwitcherHost>, cx: &mut App) {
    let target = host.read(cx).switch.as_ref().map(Switch::target);
    let Some(target) = target else { return };
    cx.background_spawn(async move {
        if let Err(err) = crate::session::close_window(target) {
            log::warn!("switcher: could not close window {target}: {err:#}");
        }
    })
    .detach();
    let left = host.update(cx, |host, cx| {
        cx.notify();
        host.switch
            .as_mut()
            .is_some_and(|switch| switch.remove(target))
    });
    if !left {
        finish(host, false, cx);
    }
}

// ---- the card ----

pub struct SwitcherView {
    host: Entity<SwitcherHost>,
    focus: FocusHandle,
}

/// How long the card waits for the keyboard before it decides: a
/// compositor that never hands it over must not leave it on screen.
const KEYBOARD_WAIT: Duration = Duration::from_millis(800);

impl SwitcherView {
    fn new(host: Entity<SwitcherHost>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&host, |_, _, cx| cx.notify()).detach();
        cx.observe_window_activation(window, |_, window, _| {
            log::info!(
                "switcher: keyboard {} (alt {})",
                if window.is_window_active() {
                    "in"
                } else {
                    "out"
                },
                window.modifiers().alt
            );
        })
        .detach();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // the quick tap: once the keyboard arrives, Alt may already be
        // up, and then no key event will ever say so
        cx.spawn_in(window, async move |this, cx| {
            let started = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(15))
                    .await;
                let state = this.update_in(cx, |_, window, _| {
                    (window.is_window_active(), window.modifiers().alt)
                });
                let Ok((active, alt)) = state else { return };
                if active {
                    // the modifiers arrive just after the keyboard
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                    let alt = this
                        .update_in(cx, |_, window, _| window.modifiers().alt)
                        .unwrap_or(alt);
                    if !alt {
                        let _ = this.update(cx, |view, cx| finish(&view.host, true, cx));
                    }
                    return;
                }
                if started.elapsed() > KEYBOARD_WAIT {
                    log::warn!("switcher: no keyboard after {KEYBOARD_WAIT:?}; switching");
                    let _ = this.update(cx, |view, cx| finish(&view.host, true, cx));
                    return;
                }
            }
        })
        .detach();
        Self { host, focus }
    }
}

fn icon(icon: Option<&Option<IconImage>>, size: f32) -> AnyElement {
    match icon.and_then(Option::as_ref) {
        Some(IconImage::Raster(raster)) => img(ImageSource::Render(raster.clone()))
            .size(px(size))
            .into_any_element(),
        Some(IconImage::Svg(bytes)) => svg().data(bytes).size(px(size)).into_any_element(),
        None => svg()
            .path("icons/apps.svg")
            .size(px(size * 0.7))
            .text_color(rgb(crate::theme::current().text_dim))
            .into_any_element(),
    }
}

/// The app tiles in one row, and how wide the card is for them.
const TILE_W: f32 = 132.;
const TILE_H: f32 = 148.;
const TILE_GAP: f32 = 8.;
const PER_ROW: usize = 6;
const CARD_PAD: f32 = 20.;

impl Render for SwitcherView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::current();
        let state = self.host.read(cx);
        let host_for_keys = self.host.clone();
        let host_for_mods = self.host.clone();
        let root = div()
            .id("switcher")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000099))
            .track_focus(&self.focus)
            .on_modifiers_changed(move |event: &ModifiersChangedEvent, _, cx| {
                log::info!("switcher: alt {}", event.modifiers.alt);
                if !event.modifiers.alt {
                    finish(&host_for_mods, true, cx);
                }
            })
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                let shift = event.keystroke.modifiers.shift;
                let host = &host_for_keys;
                let move_to = |cx: &mut App, f: &dyn Fn(&mut Switch)| {
                    host.update(cx, |host, cx| {
                        if let Some(switch) = &mut host.switch {
                            f(switch);
                        }
                        cx.notify();
                    });
                };
                match key {
                    "tab" if shift => move_to(cx, &|s| s.step(Step::Back)),
                    "tab" | "right" => move_to(cx, &|s| s.step(Step::Next)),
                    "left" => move_to(cx, &|s| s.step(Step::Back)),
                    "`" | "down" => move_to(cx, &|s| s.step(Step::Windows)),
                    "up" => move_to(cx, &|s| s.window_back()),
                    "q" => close_selected(host, cx),
                    "escape" => finish(host, false, cx),
                    "enter" | "space" => finish(host, true, cx),
                    _ => {}
                }
            });
        let Some(switch) = state.switch.clone() else {
            return root;
        };
        let per_row = switch.groups.len().clamp(1, PER_ROW);
        let card_w = per_row as f32 * TILE_W + (per_row - 1) as f32 * TILE_GAP + CARD_PAD * 2.;
        let card_w = card_w.max(440.);

        let mut tiles = div().flex().flex_wrap().justify_center().gap(px(TILE_GAP));
        for (ix, group) in switch.groups.iter().enumerate() {
            let selected = ix == switch.app;
            // how many windows, on the icon's corner, when more than one
            let count = group.windows.len();
            let badge = (count > 1).then(|| {
                div()
                    .absolute()
                    .top(px(-6.))
                    .right(px(-6.))
                    .min_w(px(20.))
                    .h(px(20.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_2()
                    .border_color(if selected {
                        rgb(theme.surface)
                    } else {
                        rgba(theme.panel_bg)
                    })
                    .bg(rgb(if selected {
                        theme.accent
                    } else {
                        theme.surface_hover
                    }))
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(if selected {
                        theme.accent_text
                    } else {
                        theme.text
                    }))
                    .child(count.min(99).to_string())
            });
            let host = self.host.clone();
            tiles = tiles.child(
                div()
                    .id(("switch-app", ix))
                    .w(px(TILE_W))
                    .h(px(TILE_H))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(12.))
                    .rounded(px(14.))
                    .when(selected, |el| {
                        el.bg(rgb(theme.surface))
                            .border_2()
                            .border_color(rgb(theme.accent))
                    })
                    .when(switch.listing && !selected, |el| el.opacity(0.5))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        host.update(cx, |host, _| {
                            if let Some(switch) = &mut host.switch {
                                switch.app = ix;
                                switch.window = 0;
                            }
                        });
                        finish(&host, true, cx);
                    })
                    .child(
                        div()
                            .relative()
                            .size(px(64.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(
                                group.app.as_ref().and_then(|id| state.icons.get(id)),
                                64.,
                            ))
                            .children(badge),
                    )
                    .child(
                        div()
                            .max_w(px(TILE_W - 16.))
                            .truncate()
                            .text_size(px(TEXT_BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme.text))
                            .child(group.name.clone()),
                    ),
            );
        }

        let group = &switch.groups[switch.app];
        let selected = &group.windows[switch.window];
        let detail: AnyElement = if switch.listing {
            let mut list = div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(6.))
                .rounded(px(RADIUS_INNER))
                .bg(rgb(theme.inset));
            for (ix, item) in group.windows.iter().enumerate() {
                let on = ix == switch.window;
                let used = item
                    .used
                    .map(|at| crate::relative_time::ago_capitalized(at.elapsed()))
                    .unwrap_or_default();
                let host = self.host.clone();
                list = list.child(
                    div()
                        .id(("switch-window", ix))
                        .h(px(44.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .rounded(px(10.))
                        .when(on, |el| {
                            el.bg(rgb(theme.surface))
                                .border_2()
                                .border_color(rgb(theme.accent))
                        })
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            host.update(cx, |host, _| {
                                if let Some(switch) = &mut host.switch {
                                    switch.window = ix;
                                }
                            });
                            finish(&host, true, cx);
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(TEXT_BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(theme.text))
                                .child(item.title.clone()),
                        )
                        .when(!used.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_none()
                                    .text_size(px(TEXT_SMALL))
                                    .text_color(rgb(theme.text_dim))
                                    .child(used),
                            )
                        })
                        .when(!item.place.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_none()
                                    .px(px(8.))
                                    .rounded(px(6.))
                                    .bg(rgb(theme.panel_bg >> 8))
                                    .text_size(px(TEXT_SMALL))
                                    .text_color(rgb(theme.text))
                                    .child(item.place.clone()),
                            )
                        }),
                );
            }
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(list)
                .child(
                    div()
                        .flex()
                        .justify_center()
                        .gap(px(18.))
                        .text_size(px(TEXT_SMALL))
                        .text_color(rgb(theme.text_dim))
                        .child("Alt+` next window of this app")
                        .child("Q closes it")
                        .child("Let go of Alt to switch"),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(10.))
                .bg(rgb(theme.inset))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(TEXT_BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(theme.text))
                                .child(selected.title.clone()),
                        )
                        .when(!selected.place.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(TEXT_SMALL))
                                    .text_color(rgb(theme.text_dim))
                                    .child(selected.place.clone()),
                            )
                        }),
                )
                .child({
                    let keycap = |label: &'static str| {
                        div()
                            .px(px(5.))
                            .rounded(px(4.))
                            .bg(rgb(theme.surface))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme.text))
                            .child(label)
                    };
                    let count = count_hint(switch.window, group.windows.len());
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap(px(3.))
                        .text_size(px(TEXT_SMALL))
                        .text_color(rgb(theme.text_dim))
                        .when_some(count.as_ref(), |el, (place, all)| {
                            el.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .text_color(rgb(theme.text))
                                    .child(format!("{place} ·"))
                                    .child(keycap("Alt+`"))
                                    .child("or")
                                    .child(keycap("↓"))
                                    .child(format!("to see {all}")),
                            )
                        })
                        .child(if count.is_some() {
                            "Q closes this one"
                        } else {
                            "Q closes it"
                        })
                })
                .into_any_element()
        };

        root.child(
            div()
                .id("switcher-card")
                .w(px(card_w))
                .p(px(CARD_PAD))
                .flex()
                .flex_col()
                .gap(px(16.))
                .rounded(px(RADIUS_SURFACE))
                .bg(rgba(theme.panel_bg))
                .shadow_lg()
                .child(tiles)
                .child(detail),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(name: &str, ids: &[u64]) -> Group {
        Group {
            key: name.into(),
            name: name.into(),
            app: Some(name.into()),
            windows: ids
                .iter()
                .map(|&id| Item {
                    id,
                    title: format!("{name} {id}"),
                    place: String::new(),
                    used: None,
                })
                .collect(),
        }
    }

    fn apps() -> Vec<Group> {
        vec![
            group("Firefox", &[1]),
            group("Koguma", &[2, 3, 4]),
            group("Higuma", &[5]),
        ]
    }

    #[test]
    fn alt_tab_lands_on_the_app_used_before() {
        let switch = Switch::start(apps(), Step::Next).unwrap();
        assert_eq!(switch.target(), 2);
        // alone, it stays on the one app
        let alone = Switch::start(vec![group("Firefox", &[1])], Step::Next).unwrap();
        assert_eq!(alone.target(), 1);
        assert!(Switch::start(Vec::new(), Step::Next).is_none());
    }

    #[test]
    fn tab_and_shift_tab_wrap() {
        let mut switch = Switch::start(apps(), Step::Next).unwrap();
        switch.step(Step::Next);
        assert_eq!(switch.target(), 5);
        switch.step(Step::Next);
        assert_eq!(switch.target(), 1, "wraps to the first");
        switch.step(Step::Back);
        assert_eq!(switch.target(), 5);
        let back = Switch::start(apps(), Step::Back).unwrap();
        assert_eq!(back.target(), 5, "Alt+Shift+Tab starts at the oldest");
    }

    #[test]
    fn the_grave_key_steps_through_one_apps_windows() {
        let mut switch = Switch::start(apps(), Step::Next).unwrap();
        switch.step(Step::Windows);
        assert!(switch.listing);
        assert_eq!(
            switch.target(),
            2,
            "another app's list starts at its newest window"
        );
        switch.step(Step::Windows);
        assert_eq!(switch.target(), 3);
        switch.window_back();
        assert_eq!(switch.target(), 2);
        // straight from the app in use: its window used before this one
        let own = Switch::start(vec![group("Koguma", &[2, 3])], Step::Windows).unwrap();
        assert_eq!(own.target(), 3);
        // Tab leaves the list
        switch.step(Step::Next);
        assert!(!switch.listing);
    }

    #[test]
    fn closing_keeps_a_sensible_selection() {
        let mut switch = Switch::start(apps(), Step::Next).unwrap();
        switch.step(Step::Windows);
        switch.step(Step::Windows);
        assert!(switch.remove(3));
        assert_eq!(switch.target(), 4);
        // the last window of an app takes the app with it
        let mut switch = Switch::start(apps(), Step::Back).unwrap();
        assert!(switch.remove(5));
        assert_eq!(switch.groups.len(), 2);
        assert!(switch.target() == 2 || switch.target() == 1);
        let mut one = Switch::start(vec![group("Firefox", &[1])], Step::Next).unwrap();
        assert!(!one.remove(1), "nothing left to switch to");
    }

    #[test]
    fn several_windows_say_how_to_reach_them() {
        assert_eq!(count_hint(0, 1), None, "one window needs no hint");
        assert_eq!(
            count_hint(0, 2),
            Some(("1 of 2 windows".into(), "both".into()))
        );
        assert_eq!(
            count_hint(2, 3),
            Some(("3 of 3 windows".into(), "all 3".into()))
        );
    }
}

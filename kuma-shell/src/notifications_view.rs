//! The notification surfaces: the toast that pops under the bar when a
//! notification arrives, and the history panel behind the bell widget.

use crate::keys::KeyTarget as _;
use kuma_platform::design;
use std::time::{Duration, Instant};

use gpui::{
    Context, Div, Entity, ImageSource, ObjectFit, Render, SharedString, Window, WindowOptions, div,
    img, layer_shell::Anchor, prelude::*, px, relative, rgb, rgba, size, svg,
};

use crate::dnd_options::{DndOptions, hours_label, quiet_hours};
use crate::imaging::IconImage;
use crate::notification_art::{ICON_SIZE, PICTURE_SIZE};
use crate::notifications::{Notification, NotificationState, Urgency, time_ago};
use crate::panel::PanelGeometry;
use crate::panel_kit as kit;
use crate::settings::Settings;

/// The toast card's corner radius: the drain bar insets itself by this so
/// it stays inside the rounded corners (gpui's overflow clip is rectangular).
const TOAST_RADIUS: f32 = design::RADIUS_SURFACE;
/// The toast window's first guess at its height; the measured-height flow
/// refines it to the content (a wrapped body makes it taller).
pub const TOAST_HEIGHT: f32 = 88.;
/// The body's line height, set so that the limits below are whole
/// lines and never cut one in half.
const BODY_LINE: f32 = 18.;
/// How tall the wrapped body may grow (two lines) before it clips;
/// toasts are taps on the shoulder, not reading panes.
const BODY_MAX_HEIGHT: f32 = 2. * BODY_LINE;
/// A prompt's body shows more (six lines): what is being approved is
/// the part that must be read.
const PROMPT_BODY_MAX_HEIGHT: f32 = 6. * BODY_LINE;
/// The toast's height bounds. The top one fits a prompt's full body
/// and two rows of buttons.
const TOAST_HEIGHT_MIN: f32 = 64.;
const TOAST_HEIGHT_MAX: f32 = 272.;

/// The space beside a button's label (`kit::button`).
const BUTTON_PADDING: f32 = design::SPACE_SM;
/// How tall the panel's list may grow before it scrolls.
const LIST_MAX_HEIGHT: f32 = 392.;
/// How often a toast asks for one height before settling for what the
/// compositor gives: a refusal must not become a redraw loop.
const RESIZE_TRIES: u8 = 5;

/// The transient banner for one arriving notification: no scrim, no
/// keyboard, one surface dismissed by any click or its own clock. The
/// clock pauses while the pointer hovers; the drain bar at the bottom
/// shows what's left of it, and the window's height measures itself.
pub struct ToastView {
    pub state: Entity<NotificationState>,
    pub notification: Notification,
    /// How long the toast hangs (the same duration the auto-close uses):
    /// the drain bar divides elapsed by it. None stays up (a prompt, or
    /// an urgent one): no clock and no drain bar.
    pub duration: Option<Duration>,
    pub started_at: Instant,
    /// When the pointer entered (the current pause), and the pause time
    /// already banked by earlier hovers.
    pub paused_at: Option<Instant>,
    pub paused_total: Duration,
    /// The live window height: refined by the measured-height flow.
    pub height: f32,
    /// Resizes asked for at this height (see `RESIZE_TRIES`).
    pub resize_tries: u8,
    /// Whether the first draw's measurement is in. That draw comes
    /// before the first configure, too early to resize.
    pub measured: bool,
}

impl ToastView {
    /// Effective elapsed time: wall time minus banked pauses and the
    /// pause in progress, if any.
    fn elapsed(&self) -> Duration {
        let mut elapsed = self.started_at.elapsed();
        if let Some(paused_at) = self.paused_at {
            elapsed = elapsed.saturating_sub(paused_at.elapsed());
        }
        elapsed.saturating_sub(self.paused_total)
    }

    /// Fraction of the toast's life remaining, 1 → 0; None never runs
    /// out.
    fn progress(&self) -> Option<f32> {
        let duration = self.duration?.as_secs_f32();
        Some((1.0 - self.elapsed().as_secs_f32() / duration).clamp(0.0, 1.0))
    }

    /// The actions that render as buttons: every one of the client's
    /// but the default, which the body's click fires instead of a
    /// button (the spec's "default" key is the banner click).
    fn actions(&self) -> Vec<(String, String)> {
        self.notification
            .actions
            .iter()
            .filter(|(key, _)| key != "default")
            .cloned()
            .collect()
    }

    /// The toast's clock: repaint ~7×/sec so the bar drains smoothly,
    /// pause while hovered, and expire when the drained time runs out,
    /// which may be much later than `duration` if the user keeps the
    /// pointer on it. Called by the toast's constructor in
    /// `notifications.rs`.
    pub fn start_ticker(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                match this.update(cx, |this, cx| {
                    cx.notify();
                    if this.progress().is_some_and(|left| left <= 0.0) {
                        expire_toast(this, cx);
                        false
                    } else {
                        true
                    }
                }) {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }
}

fn expire_toast(view: &mut ToastView, cx: &mut Context<ToastView>) {
    let state = view.state.clone();
    let id = view.notification.id;
    state.update(cx, |state, cx| state.expire_toast(id, cx));
}

/// The app's icon, or a tile with a bell. The shell's own icons are
/// glyphs, and get the tile too.
fn app_icon(icon: Option<IconImage>) -> Div {
    let theme = crate::theme::current();
    let glyph = match icon {
        Some(IconImage::Raster(image)) => {
            return div()
                .flex_none()
                .child(img(ImageSource::Render(image)).size(px(ICON_SIZE)));
        }
        Some(IconImage::Svg(bytes)) => svg().data(&bytes),
        None => svg().path("icons/bell.svg"),
    };
    div()
        .flex_none()
        .size(px(ICON_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(design::RADIUS_CONTROL))
        .bg(rgb(theme.surface))
        .child(glyph.size(px(18.)).text_color(rgb(theme.text)))
}

/// The picture it came with, cropped to a square.
fn picture(picture: &Option<IconImage>) -> Option<Div> {
    let Some(IconImage::Raster(image)) = picture else {
        return None;
    };
    Some(
        div().flex_none().child(
            img(ImageSource::Render(image.clone()))
                .size(px(PICTURE_SIZE))
                .rounded(px(design::RADIUS_CONTROL))
                .object_fit(ObjectFit::Cover),
        ),
    )
}

fn urgent_label() -> Div {
    div()
        .flex_none()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(crate::theme::URGENT))
        .child("Urgent")
}

impl Render for ToastView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.clone();
        let id = self.notification.id;
        let notification = self.notification.clone();
        // the body's click fires the client's default action when it
        // has one (the spec's "default" key), else puts the toast away
        let default_action = notification
            .actions
            .iter()
            .find(|(key, _)| key == "default")
            .map(|(key, _)| key.clone());
        let toast_state = state.clone();
        let toast_actions = self.actions();
        let progress = self.progress();
        let body_max = if progress.is_none() {
            PROMPT_BODY_MAX_HEIGHT
        } else {
            BODY_MAX_HEIGHT
        };
        let height = self.height;

        // a toast is a banner, not a drawer: plain rounded card, no coves;
        // it hangs under the bar's transparent stretch, not its content
        let content = div()
            .id("toast")
            .flex()
            .flex_col()
            .rounded(px(design::RADIUS_SURFACE))
            .bg(rgba(crate::theme::current().panel_bg))
            .border_1()
            .border_color(rgb(crate::theme::current().divider))
            .overflow_hidden()
            // hovering pauses the clock; entering starts a pause (the
            // compositor's synthesized enter-move triggers this), leaving
            // banks it
            .on_mouse_move(cx.listener(|this, _: &gpui::MouseMoveEvent, _, cx| {
                if this.paused_at.is_none() {
                    this.paused_at = Some(Instant::now());
                    cx.notify();
                }
            }))
            .on_mouse_exit(cx.listener(|this, _: &gpui::MouseExitEvent, _, cx| {
                if let Some(paused_at) = this.paused_at.take() {
                    this.paused_total += paused_at.elapsed();
                    cx.notify();
                    // deferred: the state may close this very view
                    let state = this.state.clone();
                    let id = this.notification.id;
                    cx.defer(move |cx| {
                        state.update(cx, |state, cx| state.make_way(id, cx));
                    });
                }
            }))
            // the body is the click target (default action or put away);
            // the actions row and the drain bar are siblings of it, so
            // a button click never also dismisses
            .child(
                div()
                    .id("toast-body")
                    .flex()
                    .items_start()
                    .gap(px(design::SPACE_MD))
                    .px(px(14.))
                    .pt(px(design::SPACE_MD))
                    .pb(px(design::SPACE_SM))
                    .min_h_0()
                    .flex_1()
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        toast_state.update(cx, |state, cx| match &default_action {
                            Some(key) => state.invoke(id, key.clone(), cx),
                            None => state.put_away(id, cx),
                        });
                    })
                    .child(app_icon(notification.icon.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .flex()
                                    .gap(px(design::SPACE_SM))
                                    .text_size(px(design::TEXT_SMALL))
                                    .text_color(rgb(crate::theme::current().text_dim))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .child(notification.app_name.clone()),
                                    )
                                    .when(notification.urgency == Urgency::Critical, |el| {
                                        el.child(urgent_label())
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(design::TEXT_BODY))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(crate::theme::current().text))
                                    .truncate()
                                    .child(notification.summary.clone()),
                            )
                            .when(!notification.body.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(design::TEXT_SMALL))
                                        .text_color(rgb(crate::theme::current().text))
                                        .line_height(px(BODY_LINE))
                                        .max_h(px(body_max))
                                        .overflow_hidden()
                                        .child(notification.body.clone()),
                                )
                            }),
                    )
                    .children(picture(&notification.picture)),
            )
            .when(!toast_actions.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        // the labels line up with the text
                        .pl(px(14. + ICON_SIZE + design::SPACE_MD - BUTTON_PADDING))
                        .pr(px(14.))
                        .pb(px(8.))
                        .children(toast_actions.into_iter().map(|(key, label)| {
                            let action_state = state.clone();
                            let action_key = key.clone();
                            kit::button(
                                SharedString::from(format!("toast-action-{id}-{key}")),
                                &label,
                                None,
                                kit::ButtonVariant::Ghost,
                                move |_, _, cx| {
                                    action_state.update(cx, |state, cx| {
                                        state.invoke(id, action_key.clone(), cx)
                                    });
                                },
                            )
                        })),
                )
            })
            .children(progress.map(|progress| {
                // the closing indication: the drain bar. Inset by the card's
                // corner radius: gpui's overflow clip is rectangular, so a
                // full-width bar would paint past the rounded corners.
                div().h(px(2.)).w_full().px(px(TOAST_RADIUS)).child(
                    div()
                        .h_full()
                        .w_full()
                        .rounded_full()
                        .bg(rgba(crate::theme::current().divider_soft))
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(progress))
                                .bg(rgb(crate::theme::current().accent)),
                        ),
                )
            }));

        // the measured-height flow: the content's laid-out height refines
        // this view's geometry (the calendar's pattern). The +2 covers the
        // border and drain bar that paint inside the card but outside the
        // measured child. Unlike a drawer's, a toast's surface is only
        // as big as its card, so it has to grow with it: left at its
        // first guess, it cut off the buttons under a long body.
        let view = cx.weak_entity();
        let width = 360.;
        let measured =
            crate::panel::MeasureHeight::new(content, move |content_height, window, cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                // against the surface's real height, not the last one
                // asked for: a configure can put an older size back.
                // Nothing is asked on the first draw. It comes before
                // the first configure, which would undo the resize, and
                // gpui applies a resize a moment later: a toast closed
                // by then (replaced, or closed by its client) logged
                // "window not found". The redraw asks instead.
                let surface = f32::from(window.viewport_size().height);
                let wanted = view.update(cx, |this, cx| {
                    let new_height =
                        (content_height + 2.).clamp(TOAST_HEIGHT_MIN, TOAST_HEIGHT_MAX);
                    if (this.height - new_height).abs() > 0.5 {
                        this.height = new_height;
                        this.resize_tries = 0;
                        cx.notify();
                    }
                    // the protocol's sizes are whole pixels: round up,
                    // so the bottom border is never the part lost
                    let wanted = this.height.ceil();
                    if (surface - wanted).abs() <= 0.5 {
                        this.measured = true;
                        this.resize_tries = 0;
                        return None;
                    }
                    if !this.measured {
                        this.measured = true;
                        cx.notify();
                        return None;
                    }
                    (this.resize_tries < RESIZE_TRIES).then(|| {
                        this.resize_tries += 1;
                        wanted
                    })
                });
                if let Some(height) = wanted {
                    window.resize(size(px(width), px(height)));
                }
            });

        div()
            .size_full()
            .flex()
            .child(div().w(px(width)).h(px(height)).child(measured))
    }
}

/// Toasts hang under the bar's right edge, not centered on the bar content:
/// they're transient, not drawers. `top` is just under the bar's bottom edge,
/// read from the panel host at open time.
pub fn toast_window_options(edge: f32, position: crate::settings::BarPosition) -> WindowOptions {
    // toasts pin off the bar's inner face at the screen's right; a
    // bottom bar flips them above the bar
    let (anchor, margin) = match position {
        crate::settings::BarPosition::Top => (
            Anchor::TOP | Anchor::RIGHT,
            (px(edge), px(8.), px(0.), px(0.)),
        ),
        crate::settings::BarPosition::Bottom => (
            Anchor::BOTTOM | Anchor::RIGHT,
            (px(0.), px(8.), px(edge), px(0.)),
        ),
    };
    crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-shell-toast".into(),
        app_id: "kuma-shell-toast".into(),
        anchor,
        size: size(px(360.), px(TOAST_HEIGHT)),
        margin: Some(margin),
        ..Default::default()
    })
}

/// The history panel behind the bell: newest first, DND toggle, clear-all,
/// actions invoked straight from the card.
pub struct NotificationsView {
    geometry: PanelGeometry,
    state: Entity<NotificationState>,
    /// The app groups the panel expanded (the rest render collapsed,
    /// newest card visible): keyed by app name.
    expanded: std::collections::HashSet<String>,
    settings: Entity<Settings>,
    /// Do Not Disturb's options, while they show.
    options: Option<Entity<DndOptions>>,
}

impl NotificationsView {
    pub fn new(
        state: Entity<NotificationState>,
        settings: Entity<Settings>,
        _window: &mut Window,
        cx: &mut Context<Self>,
        geometry: PanelGeometry,
    ) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        // opening the panel is seeing the notifications, and its list
        // is where new ones show until it closes
        state.update(cx, |state, cx| state.panel_opened(cx));
        cx.on_release(|this, cx| {
            this.state.update(cx, |state, cx| state.panel_closed(cx));
        })
        .detach();
        Self {
            geometry,
            state,
            expanded: std::collections::HashSet::new(),
            settings,
            options: None,
        }
    }
}

impl Render for NotificationsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let notifications: Vec<Notification> = self.state.read(cx).notifications.clone();
        let state = self.state.read(cx);
        let dnd = state.dnd_effective();
        let settings = self.settings.read(cx);
        let hours = quiet_hours(&settings.notifications)
            .map(|hours| hours_label(hours, settings.clock.twelve_hour));
        let list = if notifications.is_empty() {
            kit::empty_state(
                "icons/bell.svg",
                "No notifications",
                "New ones show up here.",
            )
            .into_any_element()
        } else {
            let groups = group_by_app(&notifications);
            div()
                .id("notification-list")
                .flex()
                .flex_col()
                .gap(px(design::SPACE_SM))
                .max_h(px(LIST_MAX_HEIGHT))
                .overflow_y_scroll()
                .children(
                    groups
                        .into_iter()
                        .map(|group| app_group(group, &self.expanded, cx)),
                )
                .into_any_element()
        };

        let header = kit::pane_header("Notifications").when(!notifications.is_empty(), |el| {
            el.child(kit::button(
                "clear-all",
                "Clear all",
                Some("icons/trash.svg"),
                kit::ButtonVariant::Ghost,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |state, cx| state.clear(cx));
                }),
            ))
        });

        let content = div()
            .flex()
            .flex_col()
            .pt(px(10.))
            .px(px(12.))
            .pb(px(12.))
            .gap_2()
            .child(header)
            .child(self.dnd_row(dnd, hours, cx))
            .children(self.options.clone())
            .child(list);

        crate::panel::measured_chrome(
            self.geometry,
            content,
            |this| &mut this.geometry.height,
            window,
            cx,
        )
    }
}

impl NotificationsView {
    /// The switch, and beside it the arrow for its options.
    fn dnd_row(&self, dnd: bool, hours: Option<String>, cx: &mut Context<Self>) -> Div {
        let theme = crate::theme::current();
        let open = self.options.is_some();
        let switch = div()
            .id("dnd-toggle")
            .flex_1()
            .min_w_0()
            .min_h(px(48.))
            .py(px(6.))
            .pl_3p5()
            .flex()
            .items_center()
            .gap_2()
            .rounded(px(design::RADIUS_INNER))
            .cursor_pointer()
            .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
            .child(
                svg()
                    .path(if dnd {
                        "icons/bell-off.svg"
                    } else {
                        "icons/bell.svg"
                    })
                    .size(px(16.))
                    .flex_none()
                    .text_color(rgb(theme.text)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(theme.text))
                    .child("Do not disturb")
                    .children(hours.filter(|_| !open).map(|hours| {
                        div()
                            .text_size(px(design::TEXT_SMALL))
                            .text_color(rgb(theme.text_dim))
                            .child(format!("Quiet hours: {hours}"))
                    })),
            )
            .child(
                div()
                    .pr(px(design::SPACE_SM))
                    .child(crate::controls::toggle_switch(dnd)),
            )
            .key_stop()
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |state, cx| state.toggle_dnd(cx));
            }));
        let arrow = div()
            .id("dnd-options")
            .w(px(44.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(design::RADIUS_INNER))
            .key_stop()
            .cursor_pointer()
            .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
            .tooltip(kit::text_tooltip(
                if open { "Hide options" } else { "Show options" }.into(),
            ))
            .child(
                svg()
                    .path(if open {
                        "icons/arrow-up.svg"
                    } else {
                        "icons/arrow-down.svg"
                    })
                    .size(px(16.))
                    .text_color(rgb(theme.text)),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.options = match this.options {
                    Some(_) => None,
                    None => {
                        let settings = this.settings.clone();
                        Some(cx.new(|cx| DndOptions::new(settings, cx)))
                    }
                };
                cx.notify();
            }));
        div()
            .flex()
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(theme.surface))
            .child(switch)
            .child(arrow)
    }
}

/// A run of consecutive notifications from one app: the panel stacks
/// them so a morning of pings reads as one row plus a count.
struct AppGroup {
    app_name: String,
    /// The newest icon in the group.
    icon: Option<IconImage>,
    /// Newest first, as the history list runs.
    notifications: Vec<Notification>,
}

impl AppGroup {
    fn len(&self) -> usize {
        self.notifications.len()
    }

    /// Whether the header says urgent: for the newest one, whose header
    /// it is, and for any that are hidden.
    fn urgent(&self, expanded: bool) -> bool {
        let covers = if expanded { 1 } else { self.len() };
        self.notifications[..covers]
            .iter()
            .any(|notification| notification.urgency == Urgency::Critical)
    }
}

/// Group consecutive same-app runs: pure list surgery, testable
/// without a context. Non-consecutive arrivals from one app stay in
/// their own places; the list's order never changes.
fn group_by_app(list: &[Notification]) -> Vec<AppGroup> {
    let mut groups: Vec<AppGroup> = Vec::new();
    for notification in list {
        match groups.last_mut() {
            Some(group) if group.app_name == notification.app_name => {
                if group.icon.is_none() {
                    group.icon = notification.icon.clone();
                }
                group.notifications.push(notification.clone());
            }
            _ => groups.push(AppGroup {
                app_name: notification.app_name.clone(),
                icon: notification.icon.clone(),
                notifications: vec![notification.clone()],
            }),
        }
    }
    groups
}

/// How strongly a card tints the panel, out of 255. Softer than the
/// controls above it, as a full list would be a wall of gray.
const CARD_TINT: u32 = 0x73;

/// One app's card: its icon and name once, then the newest
/// notification, and the rest when expanded.
fn app_group(
    group: AppGroup,
    expanded: &std::collections::HashSet<String>,
    cx: &mut Context<NotificationsView>,
) -> gpui::Stateful<Div> {
    let theme = crate::theme::current();
    let app_name = group.app_name.clone();
    let more = group.len() - 1;
    let is_expanded = more > 0 && expanded.contains(&app_name);
    let shown = if is_expanded { group.len() } else { 1 };
    // an app can have several groups: the oldest entry names this one
    let key = group.notifications[more].id;

    let toggle = (more > 0).then(|| {
        let app_name = app_name.clone();
        div()
            .id(SharedString::from(format!("group-toggle-{key}")))
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .rounded(px(design::RADIUS_CONTROL))
            .key_stop()
            .cursor_pointer()
            .hover(|el| el.bg(rgb(theme.surface)))
            .text_color(rgb(theme.accent))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.expanded.remove(&app_name) {
                    this.expanded.insert(app_name.clone());
                }
                cx.notify();
            }))
            .child(if is_expanded {
                "Show less".to_string()
            } else {
                format!("{more} more")
            })
            .child(
                gpui::svg()
                    .path(if is_expanded {
                        "icons/arrow-up.svg"
                    } else {
                        "icons/arrow-down.svg"
                    })
                    .size(px(10.))
                    .flex_none()
                    .text_color(rgb(theme.accent)),
            )
    });

    let urgent = group.urgent(is_expanded);
    div()
        .id(SharedString::from(format!("group-{key}")))
        .flex()
        .flex_none()
        .items_start()
        .gap(px(design::SPACE_MD))
        .p(px(design::SPACE_MD))
        .rounded(px(design::RADIUS_INNER))
        .bg(rgba((theme.surface << 8) | CARD_TINT))
        .child(app_icon(group.icon.clone()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(design::SPACE_SM))
                        // as tall with a toggle as without one
                        .min_h(px(24.))
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(theme.text_dim))
                        .child(div().min_w_0().truncate().child(app_name))
                        .when(urgent, |el| el.child(urgent_label()))
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_none()
                                .child(time_ago(group.notifications[0].received_at)),
                        )
                        .children(toggle),
                )
                .children(group.notifications[..shown].iter().enumerate().map(
                    |(at, notification)| {
                        div()
                            // the header has the first one's time
                            .when(at > 0, |el| {
                                el.mt(px(design::SPACE_XS))
                                    .pt(px(design::SPACE_XS))
                                    .border_t_1()
                                    .border_color(rgba(theme.divider_soft))
                            })
                            .child(notification_row(notification, at == 0, cx))
                    },
                )),
        )
}

/// One notification in its app's card: summary, body, picture and
/// actions, and what the card's header says for the first one. A click
/// dismisses it.
fn notification_row(
    notification: &Notification,
    first: bool,
    cx: &mut Context<NotificationsView>,
) -> gpui::Stateful<Div> {
    let theme = crate::theme::current();
    let id = notification.id;
    let body = notification.body.clone();
    let actions = notification.actions.clone();

    div()
        .id(SharedString::from(format!("notification-{id}")))
        .flex()
        .flex_col()
        .gap_1()
        // the highlight reaches past the text, which lines up with the
        // header's
        .mx(px(-design::SPACE_SM))
        .px(px(design::SPACE_SM))
        .py(px(design::SPACE_XS))
        .rounded(px(design::RADIUS_CONTROL))
        .key_stop()
        .cursor_pointer()
        // short of `surface`, which its buttons highlight with
        .hover(|el| el.bg(rgba((theme.surface << 8) | CARD_TINT)))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.state.update(cx, |state, cx| state.dismiss(id, 2, cx));
        }))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(design::SPACE_MD))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .text_size(px(design::TEXT_BODY))
                        .text_color(rgb(theme.text))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(design::SPACE_SM))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(notification.summary.clone()),
                                )
                                .when(!first, |el| {
                                    let urgent = notification.urgency == Urgency::Critical;
                                    el.child(
                                        div()
                                            .flex()
                                            .flex_none()
                                            .gap(px(design::SPACE_SM))
                                            .text_size(px(design::TEXT_SMALL))
                                            .text_color(rgb(theme.text_dim))
                                            .when(urgent, |el| el.child(urgent_label()))
                                            .child(time_ago(notification.received_at)),
                                    )
                                }),
                        )
                        .when(!body.is_empty(), |el| el.child(div().child(body))),
                )
                .children(picture(&notification.picture)),
        )
        .when(!actions.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    // the labels line up with the text
                    .ml(px(-BUTTON_PADDING))
                    .children(actions.into_iter().map(|(key, label)| {
                        kit::button(
                            SharedString::from(format!("action-{id}-{key}")),
                            &label,
                            None,
                            kit::ButtonVariant::Ghost,
                            cx.listener(move |this, _, _, cx| {
                                // not also a click on the row
                                cx.stop_propagation();
                                this.state
                                    .update(cx, |state, cx| state.invoke(id, key.clone(), cx));
                            }),
                        )
                    })),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notification(id: u32, app: &str) -> Notification {
        Notification {
            id,
            app_name: app.into(),
            icon: None,
            picture: None,
            summary: format!("summary {id}"),
            body: String::new(),
            actions: Vec::new(),
            urgency: crate::notifications::Urgency::Normal,
            received_at: jiff::Timestamp::now(),
            expire_timeout: -1,
            closed: false,
        }
    }

    #[test]
    fn consecutive_same_app_runs_group() {
        // the history runs newest first: ids 4, 3 are two GitLab
        // arrivals, then Files, then an older GitLab
        let list = vec![
            notification(4, "GitLab"),
            notification(3, "GitLab"),
            notification(2, "Files"),
            notification(1, "GitLab"),
        ];
        let groups = group_by_app(&list);
        // two runs of GitLab around Files: three groups
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].len(), 2);
        assert_eq!(groups[1].len(), 1);
        assert_eq!(groups[2].len(), 1);
        // newest first inside a group, order preserved overall
        assert_eq!(groups[0].notifications[0].id, 4);
        assert_eq!(groups[0].notifications[1].id, 3);
        assert_eq!(groups[2].notifications[0].id, 1);
    }

    #[test]
    fn text_is_readable_on_a_card_and_its_highlight() {
        use kuma_platform::color::contrast;
        use kuma_platform::design::MIN_CONTRAST;
        // the card's tint over a color
        let tint = |surface: u32, under: u32| {
            [16, 8, 0].into_iter().fold(0, |color, shift| {
                let (top, bottom) = ((surface >> shift) & 0xFF, (under >> shift) & 0xFF);
                color | ((top * CARD_TINT + bottom * (255 - CARD_TINT)) / 255) << shift
            })
        };
        let check = |theme: &crate::theme::Theme, name: &str| {
            let card = tint(theme.surface, theme.panel_bg >> 8);
            for (on, bg) in [("card", card), ("highlight", tint(theme.surface, card))] {
                for (what, color) in [
                    ("text", theme.text),
                    ("dim text", theme.text_dim),
                    ("a button", theme.accent),
                    ("urgent", crate::theme::URGENT),
                ] {
                    let ratio = contrast(color, bg);
                    assert!(
                        ratio >= MIN_CONTRAST,
                        "{name}: {what} is {ratio:.2}:1 on a {on}"
                    );
                }
            }
        };
        check(&crate::theme::Theme::default(), "default");
        for hue in (0..360).step_by(10) {
            for s in [0.15, 0.4, 0.7, 1.0] {
                let seed = crate::palette::Seed {
                    h: hue as f32,
                    s,
                    l: 0.5,
                };
                check(
                    &crate::palette::generate(seed),
                    &format!("hue {hue}, saturation {s}"),
                );
            }
        }
    }

    #[test]
    fn a_hidden_urgent_one_marks_its_group() {
        let mut list = vec![notification(2, "GitLab"), notification(1, "GitLab")];
        assert!(!group_by_app(&list)[0].urgent(false));
        list[1].urgency = Urgency::Critical;
        let group = &group_by_app(&list)[0];
        assert!(group.urgent(false));
        // open, it has its own label
        assert!(!group.urgent(true));
        list[0].urgency = Urgency::Critical;
        assert!(group_by_app(&list)[0].urgent(true));
    }

    #[test]
    fn a_group_has_an_icon_if_any_of_it_does() {
        let mut list = vec![notification(2, "GitLab"), notification(1, "GitLab")];
        list[1].icon = Some(IconImage::Svg(Vec::new().into()));
        assert!(group_by_app(&list)[0].icon.is_some());
    }

    #[test]
    fn a_single_app_is_one_group_and_singletons_render_plain() {
        let list = vec![notification(2, "GitLab"), notification(1, "GitLab")];
        let groups = group_by_app(&list);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 2);
        // an empty history groups to nothing
        assert!(group_by_app(&[]).is_empty());
    }
}

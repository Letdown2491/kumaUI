use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AnyView, App, Bounds, Context, Div, Entity, MouseMoveEvent, Pixels, Point, Render,
    SharedString, Window, div, img, point, prelude::*, px, rgb, rgba, size, svg,
};
use kuma_platform::design;
use log::error;

use crate::bar_fit::{Room, Side, TITLE_ROOM, fit};
use crate::clock;
use crate::scroll::{ScrollSteps, Swipe};
use crate::session::{Cast, CastTarget, SessionState};
use crate::settings::{
    BarAlign, BarPosition, BarRadius, CornerRounding, Section, Settings, WidgetConfig,
    WidgetIconSpec, WidgetKind, WidgetMode,
};
use crate::sysmon::{Playback, RecordingState, SysMon};
use crate::weather::WeatherState;

// transparent headroom below the bar content so tooltips have room to render
const TOOLTIP_ROOM: f32 = 200.;

struct WorkspaceItem {
    id: u64,
    label: String,
    /// The icon it wears, where it has one and the mode shows it.
    icon: Option<&'static str>,
    /// Whether it shows only its icon, chosen for this workspace.
    icon_only: bool,
    focused: bool,
    active: bool,
    urgent: bool,
    /// What the naming card needs to name it.
    target: crate::workspace_name::NameTarget,
}

pub struct ShellBar {
    niri: Entity<SessionState>,
    sysmon: Entity<SysMon>,
    settings: Entity<Settings>,
    notifications: Entity<crate::notifications::NotificationState>,
    tray: Entity<crate::tray::TrayState>,
    nostr: Entity<crate::nostr::NostrState>,
    weather: Entity<WeatherState>,
    widgets: Entity<crate::widgets::CustomWidgets>,
    updates: Entity<crate::updates::UpdatesState>,
    /// This surface's own output (the compositor's name, the key the
    /// surfaces map and the panel host speak): what a widget click
    /// names when it opens a panel, so the panel opens on the output
    /// whose bar was clicked.
    output: String,
    applied_geometry: Option<(f32, f32, f32, f32, f32, BarPosition)>,
    clock: String,
    scroll: ScrollSteps,
    /// The media label's current scroll, None at rest.
    marquee: Option<(Instant, crate::marquee::Pace)>,
    /// The title and artist the label last scrolled for.
    marquee_track: Option<(String, String)>,
    /// Set by the panel host on every panel transition; consumed at the next
    /// render, which snapshots the mouse position into `tooltips_suppressed_at`.
    suppress_tooltips_requested: bool,
    /// While Some, the snapshot is where the pointer sat when the panel
    /// transitioned. Tooltip builders are off, because once the scrim dies
    /// the compositor re-enters the bar with a synthesized MouseMove (no real
    /// motion) that would resurrect the last hovered tooltip. Ends at the
    /// first move to a genuinely different position.
    tooltips_suppressed_at: Option<Point<Pixels>>,
}

impl ShellBar {
    pub fn new(
        output: String,
        niri: Entity<SessionState>,
        sysmon: Entity<SysMon>,
        settings: Entity<Settings>,
        notifications: Entity<crate::notifications::NotificationState>,
        tray: Entity<crate::tray::TrayState>,
        nostr: Entity<crate::nostr::NostrState>,
        weather: Entity<WeatherState>,
        widgets: Entity<crate::widgets::CustomWidgets>,
        updates: Entity<crate::updates::UpdatesState>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&niri, |_, _, cx| cx.notify()).detach();
        cx.observe(&sysmon, |this: &mut Self, sysmon, cx| {
            let track = sysmon
                .read(cx)
                .media
                .as_ref()
                .map(|media| (media.title.clone(), media.artist.clone()));
            if this.marquee_track != track {
                this.marquee = None;
                if track.is_some() {
                    this.start_marquee(cx);
                }
                this.marquee_track = track;
            }
            cx.notify();
        })
        .detach();
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        cx.observe(&notifications, |_, _, cx| cx.notify()).detach();
        cx.observe(&tray, |_, _, cx| cx.notify()).detach();
        cx.observe(&nostr, |_, _, cx| cx.notify()).detach();
        cx.observe(&weather, |_, _, cx| cx.notify()).detach();
        cx.observe(&widgets, |_, _, cx| cx.notify()).detach();
        cx.observe(&updates, |_, _, cx| cx.notify()).detach();
        if let Some(awake) = crate::keep_awake::shared(cx) {
            cx.observe(&awake, |_, _, cx| cx.notify()).detach();
        }

        cx.spawn(async move |this, cx| {
            loop {
                let now = clock::hhmm(&clock::now());
                let alive = this
                    .update(cx, |this, cx| {
                        if this.clock != now {
                            this.clock = now;
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        })
        .detach();

        // the panel host needs to know about transitions it triggers
        let this = cx.weak_entity();
        cx.update_global(|host: &mut crate::panel::PanelHost, _| {
            host.set_bar(output.clone(), this);
        });

        Self {
            niri,
            sysmon,
            settings,
            notifications,
            tray,
            nostr,
            weather,
            widgets,
            updates,
            output,
            applied_geometry: None,
            clock: String::new(),
            scroll: ScrollSteps::default(),
            marquee: None,
            marquee_track: None,
            suppress_tooltips_requested: false,
            tooltips_suppressed_at: None,
        }
    }

    /// A panel opened or closed. Tooltip builders stay off until the pointer
    /// genuinely moves (see `tooltips_suppressed_at`).
    pub fn suppress_tooltips(&mut self, cx: &mut Context<Self>) {
        self.suppress_tooltips_requested = true;
        cx.notify();
    }

    /// Toggle a panel on this bar's own output: the click's output owns
    /// the panel, so a second monitor's bar opens its panels on the
    /// second monitor (#72).
    fn toggle_panel(&self, kind: crate::panel::PanelKind, cx: &mut App) {
        crate::panel::toggle_panel_on(&self.output, kind, cx);
    }

    /// The anchored flavor: the drawer hangs under the pointer x in
    /// this bar's own coordinates.
    /// Scroll the media label through once. One timer repaints for
    /// it, as often as the label's pace asks.
    fn start_marquee(&mut self, cx: &mut Context<Self>) {
        let started = Instant::now();
        let pace = crate::marquee::Pace::default();
        self.marquee = Some((started, pace.clone()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            while let Some(wait) = pace.get() {
                if started.elapsed() + wait >= crate::marquee::MAX_PASS {
                    break;
                }
                cx.background_executor().timer(wait).await;
                let current = this.update(cx, |this, cx| {
                    let current = this.marquee.as_ref().is_some_and(|(at, _)| *at == started);
                    if current {
                        cx.notify();
                    }
                    current
                });
                if !current.unwrap_or(false) {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                // a newer pass is not this one's to end
                if this.marquee.as_ref().is_some_and(|(at, _)| *at == started) {
                    this.marquee = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_panel_anchored(&self, kind: crate::panel::PanelKind, anchor_x: f32, cx: &mut App) {
        crate::panel::toggle_panel_anchored_on(&self.output, kind, anchor_x, cx);
    }

    /// A tray item's menu: toggle the tray-menu panel (a clean close
    /// retires the previous menu's session first), then ask the dbus
    /// task for the item's tree. The open panel renders the loading
    /// state until the snapshot lands; both calls land in one frame,
    /// so the pending flag is what the view ever sees.
    fn toggle_tray_menu(&self, service: &str, anchor_x: f32, cx: &mut App) {
        self.toggle_panel_anchored(crate::panel::PanelKind::TrayMenu, anchor_x, cx);
        self.tray.update(cx, |state, cx| {
            state.open_menu(service);
            cx.notify();
        });
    }
}

impl Render for ShellBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // only the bar's own section rides the render: the whole
        // settings document used to deep-clone here every frame (the
        // weather, dock, and idle configs included), and the sections
        // re-read the entity for their slices anyway
        let bar = self.settings.read(cx).bar.clone();
        // the workspace buttons place themselves again as they paint
        if cx.has_global::<crate::panel::PanelHost>() {
            cx.global_mut::<crate::panel::PanelHost>()
                .clear_workspace_spots(&self.output);
        }

        // consume a panel transition: tooltips gate off from this frame,
        // pinned to where the pointer sat: the compositor's synthesized
        // re-entry move lands on this exact position, so it won't unsuppress
        if self.suppress_tooltips_requested {
            self.suppress_tooltips_requested = false;
            self.tooltips_suppressed_at = Some(window.mouse_position());
        }
        // gpui keeps the last position after the pointer leaves, and a
        // tooltip with it
        let tooltips_on = self.tooltips_suppressed_at.is_none() && window.is_window_hovered();

        // Sync the window with the configured bar geometry: the surface stays
        // stretched full-width and transparent; width/align/offset are applied
        // by the content div, and the input region keeps clicks on transparent
        // areas passing through to whatever is below.
        let viewport = window.viewport_size();
        let content_width = viewport.width * bar.width.fraction();
        let content_x = match bar.align {
            BarAlign::Left => px(0.),
            BarAlign::Center => ((viewport.width - content_width) / 2.).max(px(0.)),
            BarAlign::Right => (viewport.width - content_width).max(px(0.)),
        };
        // the surface stacks [offset][strip][tooltip room] for a top
        // bar and [tooltip room][strip][offset] for a bottom one: the
        // strip's offset inside the surface flips with the bar (a
        // bottom bar's tooltips flip above the cursor via gpui's own
        // bottom-overflow handling)
        let strip_top = match bar.position {
            BarPosition::Top => bar.offset_top,
            BarPosition::Bottom => TOOLTIP_ROOM,
        };
        // content_x rides in the tuple: an align change moves the
        // content without touching height, width, or viewport, and
        // panels must hear about it or they keep centering on the old
        // alignment forever; position rides too, since it flips the
        // edge panels hang from
        let geometry = (
            bar.height,
            bar.offset_top,
            f32::from(content_width),
            f32::from(viewport.width),
            f32::from(content_x),
            bar.position,
        );
        let changed = match self.applied_geometry {
            None => true,
            Some(last) => {
                (last.0 - geometry.0).abs() > 0.5
                    || (last.1 - geometry.1).abs() > 0.5
                    || (last.2 - geometry.2).abs() > 0.5
                    || (last.3 - geometry.3).abs() > 0.5
                    || (last.4 - geometry.4).abs() > 0.5
                    || last.5 != geometry.5
            }
        };
        if changed {
            // niri kills the surface with a wp_viewport protocol error if we
            // resize before the first configure reports a real width
            if viewport.width > px(0.) {
                // a width of 0 keeps the bar stretched: sending the
                // current one would fix it there when the display changes
                window.resize(size(px(0.), px(bar.height + bar.offset_top + TOOLTIP_ROOM)));
                // panels center on the bar content's center line and sit
                // flush against the bar's inner face, measured from the
                // edge the bar hangs from
                cx.global_mut::<crate::panel::PanelHost>()
                    .report_bar_geometry(
                        &self.output,
                        crate::panel::BarGeometry {
                            content_x: content_x.into(),
                            content_width: content_width.into(),
                            bar_edge: bar.offset_top + bar.height,
                            position: bar.position,
                        },
                    );
                // re-anchor any open panel to the fresh geometry: its
                // drawer positions at render from this value
                crate::panel::refresh_open_panels(cx);
            }
            window.set_exclusive_zone(px(bar.height + bar.offset_top));
            if content_width > px(0.) {
                window.set_input_region(Some(&[Bounds {
                    origin: point(content_x, px(strip_top)),
                    size: size(content_width, px(bar.height)),
                }]));
            } else {
                window.set_input_region(None);
            }
            self.applied_geometry = Some(geometry);
        }

        let section = || div().h_full().min_w_0().overflow_hidden();

        // relative root gives the absolutely-positioned content a containing
        // block; offsets on the root element itself would be ignored
        let content = apply_corner_radii(
            div()
                .absolute()
                .top(px(strip_top))
                .left(content_x)
                .w(content_width)
                .h(px(bar.height))
                .grid()
                .grid_cols(3)
                .items_center()
                .px(px(design::SPACE_LG - BUTTON_ROOM))
                .bg(rgba(crate::theme::current().panel_bg)),
            bar.radius,
            bar.corners,
        )
        // each section shortens its own text when it is crowded, and
        // clips at its track edge: one overflowing widget (a pile of
        // tray icons) costs itself some pixels, never the bar's layout
        .children(
            [
                (Section::Left, Side::Left),
                (Section::Center, Side::Center),
                (Section::Right, Side::Right),
            ]
            .map(|(which, side)| {
                section().child(fit(
                    side,
                    cx.processor(move |this: &mut Self, room, _, cx| {
                        this.render_section(which, room, cx, tooltips_on)
                            .into_any_element()
                    }),
                ))
            }),
        );

        div()
            .size_full()
            .relative()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                // real pointer motion is what re-arms tooltips
                let Some(suppressed_at) = this.tooltips_suppressed_at else {
                    return;
                };
                let delta = event.position - suppressed_at;
                if delta.x.abs() > px(0.5) || delta.y.abs() > px(0.5) {
                    this.tooltips_suppressed_at = None;
                    cx.notify();
                }
            }))
            .child(content)
    }
}

fn apply_corner_radii(el: Div, radius: BarRadius, corners: CornerRounding) -> Div {
    match radius {
        BarRadius::None => el,
        BarRadius::Sm => self_corner(
            el,
            corners,
            |e| e.rounded_tl_sm(),
            |e| e.rounded_tr_sm(),
            |e| e.rounded_bl_sm(),
            |e| e.rounded_br_sm(),
        ),
        BarRadius::Md => self_corner(
            el,
            corners,
            |e| e.rounded_tl_md(),
            |e| e.rounded_tr_md(),
            |e| e.rounded_bl_md(),
            |e| e.rounded_br_md(),
        ),
        BarRadius::Lg => self_corner(
            el,
            corners,
            |e| e.rounded_tl_lg(),
            |e| e.rounded_tr_lg(),
            |e| e.rounded_bl_lg(),
            |e| e.rounded_br_lg(),
        ),
        BarRadius::Xl => self_corner(
            el,
            corners,
            |e| e.rounded_tl_xl(),
            |e| e.rounded_tr_xl(),
            |e| e.rounded_bl_xl(),
            |e| e.rounded_br_xl(),
        ),
    }
}

fn self_corner(
    el: Div,
    corners: CornerRounding,
    tl: impl Fn(Div) -> Div,
    tr: impl Fn(Div) -> Div,
    bl: impl Fn(Div) -> Div,
    br: impl Fn(Div) -> Div,
) -> Div {
    let el = if corners.top_left { tl(el) } else { el };
    let el = if corners.top_right { tr(el) } else { el };
    let el = if corners.bottom_left { bl(el) } else { el };
    if corners.bottom_right { br(el) } else { el }
}

/// A tooltip that reads its text fresh from its source every render, so the
/// value updates while it hangs there, not just when it first appears.
struct LiveTooltip<T> {
    source: Entity<T>,
    text: Rc<dyn Fn(&T, &App) -> SharedString>,
}

impl<T: 'static> Render for LiveTooltip<T> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = (self.text)(self.source.read(cx), cx);
        crate::panel_kit::tooltip_card(text)
    }
}

/// `text_tooltip`'s live twin: the formatter reads the source at each
/// render, so the tooltip tracks it instead of freezing at show time.
fn live_tooltip<T: 'static>(
    source: Entity<T>,
    text: impl Fn(&T, &App) -> SharedString + 'static,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = Rc::new(text);
    move |window, cx| {
        let source = source.clone();
        let text = text.clone();
        let tooltip = cx.new(|cx| {
            cx.observe(&source, |_, _, cx| cx.notify()).detach();
            LiveTooltip { source, text }
        });
        clear_of_bar(tooltip.into(), window, cx)
    }
}

fn text_tooltip(text: SharedString) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let tooltip = crate::panel_kit::text_tooltip(text);
    move |window, cx| {
        let tooltip = tooltip(window, cx);
        clear_of_bar(tooltip, window, cx)
    }
}

/// gpui puts a tooltip at the pointer, where it would cover the widget
/// it describes. Empty space between the two moves it off the bar.
struct ClearOfBar {
    tooltip: AnyView,
    above: Pixels,
    below: Pixels,
}

impl Render for ClearOfBar {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .pt(self.above)
            .pb(self.below)
            .child(self.tooltip.clone())
    }
}

fn clear_of_bar(tooltip: AnyView, window: &Window, cx: &mut App) -> AnyView {
    let (above, below) = space_off_bar(
        window.mouse_position().y.into(),
        window.viewport_size().height.into(),
    );
    cx.new(|_| ClearOfBar {
        tooltip,
        above: px(above),
        below: px(below),
    })
    .into()
}

/// The space to leave above a tooltip (below a bar at the top) or
/// below one (above a bar at the bottom), from where the pointer is in
/// the bar's window. The room for tooltips is on one side of the bar.
fn space_off_bar(pointer: f32, window_height: f32) -> (f32, f32) {
    if pointer < TOOLTIP_ROOM {
        (
            (window_height - TOOLTIP_ROOM - pointer + design::SPACE_XS).max(0.),
            0.,
        )
    } else {
        (0., pointer - TOOLTIP_ROOM + design::SPACE_XS)
    }
}

impl ShellBar {
    fn render_section(
        &self,
        section: Section,
        room: Room,
        cx: &Context<Self>,
        tooltips_on: bool,
    ) -> Div {
        // the settings' own slice, borrowed: the widgets clone was a
        // per-render copy of a Vec that never changed between frames
        let settings = self.settings.read(cx);
        // it can be narrower than its widgets, so that a long title
        // gives way instead of pushing the others off the bar. What
        // still does not fit is cut off, not drawn over what is next
        let widgets = div()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_row()
            .items_center()
            .when(section == Section::Center, |el| {
                el.gap(px(design::SPACE_LG - 2. * BUTTON_ROOM))
            })
            .children(
                settings
                    .widgets(section)
                    .iter()
                    .filter_map(|widget| self.render_widget(widget, room, cx, tooltips_on)),
            );
        // the rest is never cut off
        div()
            .h_full()
            .min_w_0()
            .flex()
            .items_center()
            .child(widgets)
            .when(section == Section::Right, |el| {
                el.when_some(self.sysmon.read(cx).recording.clone(), |el, rec| {
                    el.child(recording_indicator(&rec, cx, tooltips_on))
                })
                .when_some(sharing_state(self, cx), |el, (casts, what)| {
                    el.child(sharing_indicator(&casts, &what, cx, tooltips_on))
                })
                .when(settings.shows_quick_settings(), |el| {
                    el.child(quick_settings_button(cx, tooltips_on))
                })
            })
    }
}

impl ShellBar {
    fn render_widget(
        &self,
        widget: &WidgetConfig,
        room: Room,
        cx: &Context<Self>,
        tooltips_on: bool,
    ) -> Option<AnyElement> {
        let niri = self.niri.read(cx);
        let sysmon = self.sysmon.read(cx);
        // the built-ins' arms all read the kind: extract it once, and a
        // custom placement hands off to its own arm
        let kind: WidgetKind = match widget.kind.builtin() {
            Some(kind) => kind,
            None => return self.render_custom(widget, cx, tooltips_on),
        };
        let mut widget = widget.clone();
        widget.mode = room.mode(kind, widget.mode, needs_attention(kind, sysmon));
        match kind {
            WidgetKind::Workspaces => {
                let settings = self.settings.read(cx);
                // Text mode wears none
                let icon_of = |workspace: &crate::session::Workspace| {
                    (widget.mode != WidgetMode::Text)
                        .then(|| crate::app_workspaces::icon_of(settings, workspace))
                        .flatten()
                };
                let workspaces: Vec<WorkspaceItem> = niri
                    .workspaces_on(workspace_output(niri, &self.output))
                    .into_iter()
                    .map(|workspace| WorkspaceItem {
                        id: workspace.id,
                        label: workspace
                            .name
                            .clone()
                            .unwrap_or_else(|| workspace.idx.to_string()),
                        icon: icon_of(workspace),
                        icon_only: workspace
                            .own_name()
                            .is_some_and(|name| settings.workspace_icon_only(name)),
                        focused: workspace.is_focused,
                        active: workspace.is_active,
                        urgent: workspace.is_urgent,
                        target: crate::workspace_name::NameTarget::of(workspace),
                    })
                    .collect();
                Some(
                    workspaces_widget(&workspaces, widget.mode, &self.output, cx, tooltips_on)
                        .into_any_element(),
                )
            }
            WidgetKind::WindowTitle => {
                let title = niri
                    .current_window()
                    .and_then(|window| window.title.clone())
                    .filter(|title| !title.is_empty())?;
                Some(
                    window_title_widget(&title, tooltips_on)
                        .when(room.measuring, |el| el.max_w(px(TITLE_ROOM)))
                        .into_any_element(),
                )
            }
            WidgetKind::KeyboardLayout => {
                // the mirror's layout report: a session with no report,
                // or with a single layout, has nothing to indicate
                let layouts = niri
                    .keyboard_layouts()
                    .filter(|layouts| layouts.names.len() >= 2)?;
                let code = crate::keyboard::codes(&layouts.names)
                    .get(layouts.current_idx)
                    .cloned()
                    .unwrap_or_default();
                Some(
                    bar_button("widget-keyboard-layout")
                        .gap_1()
                        .on_click(cx.listener(|_, _, _, cx| {
                            // the click cycles: the compositor's own
                            // next is the native model for an ordered
                            // list, and the tooltip says so
                            cx.background_spawn(async move {
                                if let Err(err) = crate::session::switch_layout(
                                    crate::session::LayoutTarget::Next,
                                ) {
                                    error!("switch-layout failed: {err:#}");
                                }
                            })
                            .detach();
                        }))
                        .when(tooltips_on, |el| {
                            // live: a click changes it under the pointer
                            el.tooltip(live_tooltip(self.niri.clone(), |niri, _| {
                                let name = niri
                                    .keyboard_layouts()
                                    .and_then(|layouts| layouts.names.get(layouts.current_idx))
                                    .map_or("unknown", String::as_str);
                                format!("Keyboard layout: {name} (click to cycle)").into()
                            }))
                        })
                        .child(
                            svg()
                                .path("icons/keyboard.svg")
                                .flex_none()
                                .size(px(16.))
                                .text_color(rgb(crate::theme::current().text)),
                        )
                        .child(
                            div()
                                .h(px(16.))
                                .flex()
                                .items_center()
                                .text_size(px(design::TEXT_BODY))
                                .text_color(rgb(crate::theme::current().text))
                                .child(code),
                        )
                        .into_any_element(),
                )
            }
            WidgetKind::Apps => Some(
                bar_button("widget-apps")
                    .when(tooltips_on, |el| el.tooltip(text_tooltip("Apps".into())))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_panel(crate::panel::PanelKind::Launcher, cx)
                    }))
                    .child(
                        svg()
                            .path("icons/apps.svg")
                            .size(px(16.))
                            .text_color(rgb(crate::theme::current().text)),
                    )
                    .into_any_element(),
            ),
            WidgetKind::System => {
                let theme = crate::theme::current();
                let parts = sysmon.system_text(widget.mode != WidgetMode::Icon);
                let warns = !sysmon.system_alerts.is_empty();
                let body = (!parts.is_empty()).then(|| {
                    div()
                        .id("system-text")
                        .min_w_0()
                        .overflow_hidden()
                        .h(px(16.))
                        .flex()
                        .items_center()
                        .gap(px(design::SPACE_SM))
                        .text_size(px(design::TEXT_BODY))
                        .whitespace_nowrap()
                        .children(parts.into_iter().map(|(text, warns)| {
                            div()
                                .text_color(rgb(if warns {
                                    crate::theme::WARNING
                                } else {
                                    theme.text
                                }))
                                .when(warns, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
                                .child(text)
                        }))
                });
                Some(
                    sys_widget(
                        kind,
                        // the body stands in for the widget's own text
                        WidgetMode::Icon,
                        None,
                        if warns {
                            crate::theme::WARNING
                        } else {
                            theme.text
                        },
                        |sysmon: &SysMon, _| {
                            if sysmon.system_alerts.is_empty() {
                                return "System: all fine".into();
                            }
                            let lines: Vec<_> = sysmon
                                .system_alerts
                                .iter()
                                .map(crate::system_alert::Alert::text)
                                .collect();
                            lines.join("\n").into()
                        },
                        widget_icon(kind),
                        tooltips_on,
                        self.sysmon.clone(),
                        body,
                    )
                    .cursor_pointer()
                    // centered, as every combined panel opens
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_panel(crate::panel::PanelKind::System, cx)
                    }))
                    .into_any_element(),
                )
            }
            WidgetKind::Status => {
                let theme = crate::theme::current();
                let number = |text: String, color: u32| {
                    div()
                        .text_size(px(design::TEXT_BODY))
                        .text_color(rgb(color))
                        .child(text)
                };
                let glyph = |icon: gpui::Svg, color: u32| {
                    icon.size(px(16.)).flex_none().text_color(rgb(color))
                };
                let network = sysmon.network.as_ref().map(|network| {
                    let (icon, color) = network_glyph(network);
                    glyph(svg().path(icon), color)
                });
                let volume = sysmon.volume.map(|volume| {
                    let (icon, color) = if volume.muted {
                        ("icons/volume-muted.svg", theme.text_dim)
                    } else {
                        ("icons/volume.svg", theme.text)
                    };
                    // as tall as the button, so it is easy to scroll on
                    div()
                        .id("status-volume")
                        .h_full()
                        .px(px(5.))
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(glyph(svg().path(icon), color))
                        .when(widget.mode != WidgetMode::Icon, |el| {
                            el.child(number(format!("{}%", volume.percent), color))
                        })
                        .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
                            let steps = this.scroll.take(
                                WidgetKind::Status,
                                event.delta,
                                Swipe::Repeats,
                                Instant::now(),
                            );
                            if steps != 0 {
                                this.sysmon
                                    .update(cx, |sysmon, cx| sysmon.request_volume(steps * 5, cx));
                            }
                        }))
                });
                let battery = sysmon.battery.map(|battery| {
                    let low = battery.percent <= 15 && !battery.on_ac;
                    let color = if low {
                        crate::theme::URGENT
                    } else {
                        theme.text
                    };
                    let icon = battery_icon_svg(battery.percent, battery.charging, battery.on_ac);
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(glyph(svg().data(&icon), color))
                        .child(
                            number(format!("{}%", battery.percent.min(100)), color)
                                .when(low, |el| el.font_weight(gpui::FontWeight::SEMIBOLD)),
                        )
                });
                // with nothing to read, it still opens the panel
                let empty = network.is_none() && volume.is_none() && battery.is_none();
                let awake = awake_status(cx)
                    .is_some()
                    .then(|| awake_icon().into_any_element());
                // the mockup's 28px, on the bars with room for it
                let height = (self.settings.read(cx).bar.height - 8.).clamp(16., 28.);
                Some(
                    // a pill of its own, which the highlight lightens
                    bar_area("widget-Status")
                        .flex_none()
                        .cursor_pointer()
                        .group(BUTTON)
                        .when(tooltips_on, |el| {
                            el.tooltip(live_tooltip(self.sysmon.clone(), |sysmon: &SysMon, cx| {
                                awake_tooltip(status_tooltip(sysmon), cx).into()
                            }))
                        })
                        .child(StatusPill {
                            height,
                            contents: awake
                                .into_iter()
                                .chain(network.map(IntoElement::into_any_element))
                                .chain(volume.map(IntoElement::into_any_element))
                                .chain(battery.map(IntoElement::into_any_element))
                                .chain(empty.then(|| {
                                    glyph(svg().path("icons/sliders.svg"), theme.text)
                                        .into_any_element()
                                }))
                                .collect(),
                        })
                        // centered, as Settings is: one opens the other
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_panel(crate::panel::PanelKind::QuickSettings, cx)
                        }))
                        .into_any_element(),
                )
            }
            WidgetKind::Cpu => sysmon.cpu.map(|usage| {
                let percent = (usage * 100.0).round() as u32;
                // the bar stays lean: the icon says CPU, the text only
                // has to say how much; detail lives in the panel the
                // click opens
                let text = match widget.mode {
                    // the clock's two faces are text-only dials and
                    // never arrive on a readout: the load clamps a
                    // stray placement to its kind's default, but the
                    // arms stay honest to the enum
                    WidgetMode::Text
                    | WidgetMode::DateTime
                    | WidgetMode::Time
                    | WidgetMode::Date => Some(format!("CPU: {percent}%")),
                    WidgetMode::IconText => Some(format!("{percent}%")),
                    WidgetMode::Icon => None,
                };
                sys_widget(
                    kind,
                    widget.mode,
                    text,
                    crate::theme::current().text,
                    move |sysmon: &SysMon, _| {
                        let percent = sysmon
                            .cpu
                            .map(|usage| (usage * 100.0).round() as u32)
                            .unwrap_or(0);
                        let mut lines = vec![format!("CPU usage: {percent}%")];
                        if let Some(cores) = &sysmon.cpu_cores {
                            let per_core: Vec<String> = cores
                                .iter()
                                .map(|core| format!("{}%", (core * 100.0).round()))
                                .collect();
                            lines.push(format!("Per core: {}", per_core.join(" ")));
                        }
                        if let Some(temp) = sysmon.temp {
                            lines.push(format!("Temperature: {temp}°C"));
                        }
                        if let Some((loads, procs)) = sysmon.loadavg {
                            lines.push(format!(
                                "Load: {:.2} {:.2} {:.2} ({procs} processes)",
                                loads[0], loads[1], loads[2]
                            ));
                        }
                        if let Some(secs) = sysmon.uptime {
                            let days = secs / 86_400;
                            let hours = (secs % 86_400) / 3600;
                            let minutes = (secs % 3600) / 60;
                            lines.push(if days > 0 {
                                format!("Up: {days}d {hours}h")
                            } else if hours > 0 {
                                format!("Up: {hours}h {minutes}m")
                            } else {
                                format!("Up: {minutes}m")
                            });
                        }
                        lines.join("\n").into()
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Cpu, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Volume => sysmon.volume.map(|volume| {
                let muted = volume.muted;
                let text = if muted {
                    "MUTED".to_string()
                } else {
                    format!("{}%", volume.percent)
                };
                sys_widget(
                    kind,
                    widget.mode,
                    Some(text),
                    if muted {
                        crate::theme::URGENT
                    } else {
                        crate::theme::current().text
                    },
                    move |sysmon: &SysMon, _| match sysmon.volume {
                        Some(volume) if volume.muted => "Volume muted".into(),
                        Some(volume) => format!("Volume: {}%", volume.percent).into(),
                        None => "Volume unknown".into(),
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
                    let steps = this.scroll.take(
                        WidgetKind::Volume,
                        event.delta,
                        Swipe::Repeats,
                        Instant::now(),
                    );
                    if steps != 0 {
                        this.sysmon
                            .update(cx, |sysmon, cx| sysmon.request_volume(steps * 5, cx));
                    }
                }))
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    // hang the mini panel under the pointer, i.e. under this widget
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Volume, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Brightness => sysmon.brightness.map(|brightness| {
                sys_widget(
                    kind,
                    widget.mode,
                    Some(format!("{}%", brightness.percent)),
                    crate::theme::current().text,
                    move |sysmon: &SysMon, _| match sysmon.brightness {
                        Some(brightness) => format!("Brightness: {}%", brightness.percent).into(),
                        None => "Brightness unknown".into(),
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
                    let steps = this.scroll.take(
                        WidgetKind::Brightness,
                        event.delta,
                        Swipe::Repeats,
                        Instant::now(),
                    );
                    if steps != 0 {
                        this.sysmon
                            .update(cx, |sysmon, cx| sysmon.request_brightness(steps * 5, cx));
                    }
                }))
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Brightness, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Ram => sysmon.ram.map(|ram| {
                let percent = ram.percent;
                let text = match widget.mode {
                    WidgetMode::Text
                    | WidgetMode::DateTime
                    | WidgetMode::Time
                    | WidgetMode::Date => Some(format!("RAM: {percent}%")),
                    WidgetMode::IconText => Some(format!("{percent}%")),
                    WidgetMode::Icon => None,
                };
                sys_widget(
                    kind,
                    widget.mode,
                    text,
                    crate::theme::current().text,
                    move |sysmon: &SysMon, _| match sysmon.ram {
                        Some(ram) => format!(
                            "Memory: {} of {}",
                            kuma_platform::format::human_bytes(ram.used_mib * 1024 * 1024),
                            kuma_platform::format::human_bytes(ram.total_mib * 1024 * 1024),
                        )
                        .into(),
                        None => "Memory unknown".into(),
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Ram, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Temp => sysmon.temp.map(|temp| {
                // hot enough to care: the alarm color says the fans
                // are losing
                let color = if temp >= 85 {
                    crate::theme::URGENT
                } else {
                    crate::theme::current().text
                };
                let text = match widget.mode {
                    WidgetMode::Text
                    | WidgetMode::DateTime
                    | WidgetMode::Time
                    | WidgetMode::Date => Some(format!("TEMP: {temp}°C")),
                    WidgetMode::IconText => Some(format!("{temp}°C")),
                    WidgetMode::Icon => None,
                };
                sys_widget(
                    kind,
                    widget.mode,
                    text,
                    color,
                    move |sysmon: &SysMon, _| match sysmon.temp {
                        Some(temp) => format!("CPU temperature: {temp}°C").into(),
                        None => "CPU temperature unknown".into(),
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Temp, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Disk => sysmon.disk.clone().map(|disk| {
                let percent = disk.percent;
                let text = match widget.mode {
                    WidgetMode::Text
                    | WidgetMode::DateTime
                    | WidgetMode::Time
                    | WidgetMode::Date => Some(format!("DISK: {percent}%")),
                    WidgetMode::IconText => Some(format!("{percent}%")),
                    WidgetMode::Icon => None,
                };
                sys_widget(
                    kind,
                    widget.mode,
                    text,
                    if percent >= 90 {
                        crate::theme::URGENT
                    } else {
                        crate::theme::current().text
                    },
                    move |sysmon: &SysMon, _| match sysmon.disk.clone() {
                        Some(disk) => format!(
                            "{}: {} of {} used",
                            disk.mount,
                            kuma_platform::format::human_bytes(disk.used_mib * 1024 * 1024),
                            kuma_platform::format::human_bytes(disk.total_mib * 1024 * 1024),
                        )
                        .into(),
                        None => "Disk unknown".into(),
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Disk, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Mic => sysmon.mic.map(|mic| {
                let muted = mic.muted;
                let text = if muted {
                    "MUTED".to_string()
                } else {
                    format!("{}%", mic.percent)
                };
                sys_widget(
                    kind,
                    widget.mode,
                    Some(text),
                    if muted {
                        crate::theme::URGENT
                    } else {
                        crate::theme::current().text
                    },
                    move |sysmon: &SysMon, _| match sysmon.mic {
                        Some(mic) if mic.muted => "Microphone muted".into(),
                        Some(mic) => format!("Microphone: {}%", mic.percent).into(),
                        None => "Microphone unknown".into(),
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Mic, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::PowerProfile => sysmon.power_profile.map(|profile| {
                let label = profile.title();
                sys_widget(
                    kind,
                    widget.mode,
                    Some(label.to_string()),
                    if profile == crate::sysmon::PowerProfile::Performance {
                        crate::theme::URGENT
                    } else {
                        crate::theme::current().text
                    },
                    move |sysmon: &SysMon, _| match sysmon.power_profile {
                        Some(profile) => format!("Power profile: {}", profile.title()).into(),
                        None => "Power profile unknown".into(),
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    // hang the popup under the pointer, i.e. under this widget
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::PowerProfile, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Media => sysmon.media.clone().map(|media| {
                let theme = crate::theme::current();
                let playing = media.status == Playback::Playing;
                let pass = self.marquee.clone();
                let label = (widget.mode != WidgetMode::Icon).then(|| {
                    crate::marquee::label(
                        crate::marquee::Label {
                            title: media.title,
                            artist: media.artist,
                            title_color: if playing { theme.text } else { theme.text_dim },
                            artist_color: theme.text_dim,
                        },
                        pass,
                    )
                    .when(room.measuring, |el| el.max_w(px(TITLE_ROOM)))
                });
                let enabled = sysmon
                    .media_player()
                    .is_some_and(|player| player.can_play_pause);
                // the button stands in for the icon, except in icon
                // mode: something there must still open the panel
                let icon = (widget.mode == WidgetMode::Icon)
                    .then(|| widget_icon(kind))
                    .flatten();
                let body = div()
                    .id("media-body")
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(design::SPACE_SM))
                    .child(media_button(playing, enabled, cx))
                    .children(label);
                sys_widget(
                    kind,
                    // the body replaces the widget's own text
                    WidgetMode::Icon,
                    None,
                    if playing {
                        theme.accent
                    } else {
                        theme.text_dim
                    },
                    move |sysmon: &SysMon, _| {
                        let Some(media) = &sysmon.media else {
                            return "No media".into();
                        };
                        let text = if media.artist.is_empty() {
                            media.title.clone()
                        } else {
                            format!("{} – {}", media.artist, media.title)
                        };
                        match media.status {
                            Playback::Playing => {
                                format!("Playing on {}: {text}", media.player).into()
                            }
                            Playback::Paused => {
                                format!("Paused on {}: {text}", media.player).into()
                            }
                            Playback::Stopped => format!("Stopped: {text}").into(),
                        }
                    },
                    icon,
                    tooltips_on,
                    self.sysmon.clone(),
                    Some(body),
                )
                .min_w_0()
                .cursor_pointer()
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if *hovered && this.marquee.is_none() {
                        this.start_marquee(cx);
                    }
                }))
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Media, anchor, cx)
                }))
                .on_aux_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    // aux clicks cover middle and right
                    if matches!(
                        event,
                        gpui::ClickEvent::Mouse(event)
                            if event.down.button == gpui::MouseButton::Middle
                    ) {
                        this.sysmon.update(cx, |sysmon, cx| {
                            sysmon.request_media(crate::media::MediaAct::PlayPause, cx)
                        });
                    }
                }))
                .on_scroll(cx.listener(move |this, event: &gpui::ScrollEvent, _, cx| {
                    let steps = this.scroll.take(
                        WidgetKind::Media,
                        event.delta,
                        Swipe::Once,
                        Instant::now(),
                    );
                    let act = if steps > 0 {
                        crate::media::MediaAct::Next
                    } else {
                        crate::media::MediaAct::Previous
                    };
                    for _ in 0..steps.abs() {
                        this.sysmon
                            .update(cx, |sysmon, cx| sysmon.request_media(act, cx));
                    }
                }))
                .into_any_element()
            }),
            WidgetKind::Battery => sysmon.battery.map(|battery| {
                let low = battery.percent <= 15 && !battery.on_ac;
                // the kernel's capacity field is 0-100 by ABI, but a
                // nonstandard driver can report otherwise: the icon
                // clamps its level, the text clamps too, so neither can
                // render a nonsense "150%"
                let percent = battery.percent.min(100);
                let text = format!("{}{}%", if battery.charging { "↑" } else { "" }, percent);
                sys_widget(
                    kind,
                    widget.mode,
                    Some(text),
                    if low {
                        crate::theme::URGENT
                    } else {
                        crate::theme::current().text
                    },
                    move |sysmon: &SysMon, _| {
                        let status = sysmon.battery.map(|battery| {
                            if battery.percent >= 100 {
                                "full"
                            } else if battery.charging {
                                "charging"
                            } else if battery.on_ac {
                                "on AC (held)"
                            } else {
                                "discharging"
                            }
                        });
                        match (sysmon.battery, status) {
                            (Some(battery), Some(status)) => {
                                format!("Battery: {}% ({status})", battery.percent.min(100)).into()
                            }
                            _ => "Battery unknown".into(),
                        }
                    },
                    Some(WidgetIcon::Data(battery_icon_svg(
                        battery.percent,
                        battery.charging,
                        battery.on_ac,
                    ))),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Battery, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Weather => {
                let state = self.weather.read(cx);
                let weather_cfg = &self.settings.read(cx).weather;
                let fahrenheit = weather_cfg.fahrenheit;
                // only weather gone old is dim: with no location yet,
                // the cloud is there to be clicked
                let dim = weather_cfg.resolved.is_some() && state.stale();
                let color = if dim {
                    crate::theme::current().text_dim
                } else {
                    crate::theme::current().text
                };
                let text = state.current.as_ref().and_then(|current| {
                    let temp = WeatherState::format_temp(fahrenheit, current.temp_c);
                    match widget.mode {
                        WidgetMode::Icon => None,
                        WidgetMode::IconText => Some(temp.trim_end_matches(['F', 'C']).to_string()),
                        WidgetMode::Text
                        | WidgetMode::DateTime
                        | WidgetMode::Time
                        | WidgetMode::Date => Some(temp),
                    }
                });
                // with nothing to say yet, there is always the icon
                let mode = if text.is_some() {
                    widget.mode
                } else {
                    WidgetMode::Icon
                };
                let condition_icon = state.current.as_ref().map_or("icons/cloud.svg", |current| {
                    WeatherState::condition(current.code).1
                });
                let weather_entity = self.weather.clone();
                let settings_entity = self.settings.clone();
                Some(
                    sys_widget(
                        kind,
                        mode,
                        text,
                        color,
                        move |_: &SysMon, cx: &gpui::App| {
                            let state = weather_entity.read(cx);
                            let weather_cfg = &settings_entity.read(cx).weather;
                            match (&state.current, &weather_cfg.resolved) {
                                (Some(current), Some(resolved)) => {
                                    let temp = |celsius| {
                                        WeatherState::format_temp(weather_cfg.fahrenheit, celsius)
                                    };
                                    format!(
                                        "{}: {}, {}, feels like {}{}",
                                        resolved.label,
                                        WeatherState::condition(current.code).0,
                                        temp(current.temp_c),
                                        temp(current.feels_c),
                                        if state.stale() { " (out of date)" } else { "" }
                                    )
                                    .into()
                                }
                                (_, None) => "Weather: choose a location".into(),
                                (None, Some(resolved)) if state.failed => {
                                    format!("{}: couldn't get the weather", resolved.label).into()
                                }
                                (None, Some(resolved)) => {
                                    format!("{}: getting the weather", resolved.label).into()
                                }
                            }
                        },
                        Some(WidgetIcon::Path(condition_icon)),
                        tooltips_on,
                        self.sysmon.clone(),
                        None,
                    )
                    .cursor_pointer()
                    .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                        let anchor = f32::from(event.position().x);
                        this.toggle_panel_anchored(crate::panel::PanelKind::Weather, anchor, cx)
                    }))
                    .into_any_element(),
                )
            }
            WidgetKind::Clock => {
                let locale = clock::locale();
                let today = clock::now().date();
                let date = clock::long_date(today, locale);
                // the dial is what the clock says: the fuller face
                // carries the compact day beside the time, the bare
                // face the time alone, the date face the day alone,
                // and none of them wears an icon. The date names
                // follow the system locale like the time follows the
                // system zone.
                let twelve_hour = self.settings.read(cx).clock.twelve_hour;
                let time = crate::settings::parse_hhmm(&self.clock)
                    .map(|(hour, minute)| crate::settings::format_time(hour, minute, twelve_hour))
                    .unwrap_or_default();
                let text = match widget.mode {
                    WidgetMode::Time => time,
                    WidgetMode::Date => clock::short_date(today, locale),
                    _ => format!("{} · {time}", clock::short_date(today, locale)),
                };
                Some(
                    sys_widget(
                        kind,
                        WidgetMode::Text,
                        Some(text),
                        crate::theme::current().text,
                        move |_: &SysMon, _| date.clone().into(),
                        widget_icon(kind),
                        tooltips_on,
                        self.sysmon.clone(),
                        None,
                    )
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_panel(crate::panel::PanelKind::Calendar, cx)
                    }))
                    .into_any_element(),
                )
            }
            WidgetKind::Bluetooth => sysmon.bluetooth.clone().map(|bt| {
                let connected: Vec<&crate::sysmon::BluetoothDevice> = bt
                    .devices
                    .iter()
                    .filter(|device| device.connected)
                    .collect();
                let (color, text) = if !bt.enabled {
                    (crate::theme::current().text_dim, None)
                } else if connected.is_empty() {
                    (crate::theme::current().text, None)
                } else {
                    (
                        crate::theme::current().accent,
                        Some(connected.len().to_string()),
                    )
                };
                sys_widget(
                    kind,
                    widget.mode,
                    text,
                    color,
                    move |sysmon: &SysMon, _| {
                        let Some(bt) = &sysmon.bluetooth else {
                            return "Bluetooth: unknown".into();
                        };
                        if !bt.enabled {
                            "Bluetooth: off".into()
                        } else {
                            let names: Vec<String> = bt
                                .devices
                                .iter()
                                .filter(|device| device.connected)
                                .map(|device| device.alias.clone())
                                .collect();
                            if names.is_empty() {
                                "Bluetooth: on, no devices connected".into()
                            } else {
                                format!("Bluetooth: {}", names.join(", ")).into()
                            }
                        }
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Bluetooth, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Internet => sysmon.network.clone().map(|net| {
                let text = if !net.online {
                    Some("offline".to_string())
                } else if net.wifi {
                    net.ssid.clone()
                } else {
                    None
                };
                sys_widget(
                    kind,
                    widget.mode,
                    text,
                    if net.online {
                        crate::theme::current().text
                    } else {
                        crate::theme::URGENT
                    },
                    move |sysmon: &SysMon, _| {
                        let Some(net) = &sysmon.network else {
                            return "Network: unknown".into();
                        };
                        if !net.online {
                            "Network: offline".into()
                        } else if net.wifi {
                            match net.ssid.as_deref() {
                                Some(ssid) if !ssid.is_empty() => format!("Wi-Fi: {ssid}").into(),
                                // a hidden network broadcasts no name:
                                // the tooltip says connected, not a blank
                                _ => "Wi-Fi: connected (hidden network)".into(),
                            }
                        } else {
                            "Ethernet: connected".into()
                        }
                    },
                    widget_icon(kind),
                    tooltips_on,
                    self.sysmon.clone(),
                    None,
                )
                .cursor_pointer()
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                    let anchor = f32::from(event.position().x);
                    this.toggle_panel_anchored(crate::panel::PanelKind::Wifi, anchor, cx)
                }))
                .into_any_element()
            }),
            WidgetKind::Vpn => {
                let net = sysmon.network.clone();
                // the existence gate: no VPN connections defined in
                // NetworkManager means this widget never renders, not
                // even as a dim chip
                let defined = net.as_ref().is_some_and(|net| !net.vpn_defined.is_empty());
                if !defined {
                    return None;
                }
                let active = net.as_ref().and_then(|net| net.vpn.clone());
                let lit = active.is_some();
                Some(
                    sys_widget(
                        kind,
                        // off, the dim icon says it all
                        if lit { widget.mode } else { WidgetMode::Icon },
                        active,
                        if lit {
                            crate::theme::current().text
                        } else {
                            crate::theme::current().text_dim
                        },
                        move |sysmon: &SysMon, _| match sysmon
                            .network
                            .as_ref()
                            .and_then(|net| net.vpn.clone())
                        {
                            Some(name) => format!("VPN: {name}").into(),
                            None => "VPN: off".into(),
                        },
                        widget_icon(kind),
                        tooltips_on,
                        self.sysmon.clone(),
                        None,
                    )
                    .cursor_pointer()
                    .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                        let anchor = f32::from(event.position().x);
                        this.toggle_panel_anchored(crate::panel::PanelKind::Wifi, anchor, cx)
                    }))
                    .into_any_element(),
                )
            }
            WidgetKind::Notifications => {
                let state = self.notifications.read(cx);
                let unread = state.unread();
                let dnd = state.dnd_effective();
                let text = if unread > 0 {
                    Some(unread.to_string())
                } else {
                    None
                };
                let color = if unread > 0 {
                    crate::theme::current().accent
                } else if dnd {
                    crate::theme::current().text_dim
                } else {
                    crate::theme::current().text
                };
                // live tooltip: re-reads the state each time it renders
                let notifications = self.notifications.clone();
                let tooltip = move |_: &SysMon, cx: &App| {
                    let state = notifications.read(cx);
                    let mode = if state.scheduled {
                        "do not disturb (quiet hours)"
                    } else if state.dnd {
                        "do not disturb"
                    } else {
                        "on"
                    };
                    if state.dnd_effective() {
                        format!(
                            "Notifications: {} ({} in history)",
                            mode,
                            state.notifications.len()
                        )
                        .into()
                    } else {
                        format!(
                            "Notifications: {} ({} in history, {} waiting)",
                            mode,
                            state.notifications.len(),
                            state.unread()
                        )
                        .into()
                    }
                };
                Some(
                    sys_widget(
                        kind,
                        widget.mode,
                        text,
                        color,
                        tooltip,
                        if dnd {
                            Some(WidgetIcon::Path("icons/bell-off.svg"))
                        } else {
                            widget_icon(kind)
                        },
                        tooltips_on,
                        self.sysmon.clone(),
                        None,
                    )
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_panel(crate::panel::PanelKind::Notifications, cx)
                    }))
                    .into_any_element(),
                )
            }
            WidgetKind::Updates => {
                // the count beside the icon, gone entirely when the
                // base is current: a widget with nothing to say says
                // nothing. Security updates tint it the accent, the
                // same tell the bell carries.
                let state = self.updates.read(cx);
                // kumaOS machinery: without `kuma` there is nothing to
                // drive, and a widget with nothing to say says nothing
                if !state.available {
                    return None;
                }
                // firmware counts with the packages, and firmware that
                // waits for the restart is a staged result like any other
                let count = state.pending_count();
                let release = state.release_behind();
                let staged = state.restart_waiting();
                if count == 0 && !release && !state.stale && !staged {
                    return None;
                }
                // once something is staged, all that is left is the
                // restart, whatever the last check said
                let text = (count > 0 && !staged).then(|| count.to_string());
                let color = if staged || release || state.security > 0 {
                    crate::theme::current().accent
                } else if state.stale {
                    crate::theme::current().text_dim
                } else {
                    crate::theme::current().text
                };
                let updates = self.updates.clone();
                let tooltip = move |_: &SysMon, cx: &App| updates_tooltip(updates.read(cx)).into();
                Some(
                    sys_widget(
                        kind,
                        widget.mode,
                        text,
                        color,
                        tooltip,
                        if staged {
                            Some(WidgetIcon::Path("icons/refresh.svg"))
                        } else {
                            widget_icon(kind)
                        },
                        tooltips_on,
                        self.sysmon.clone(),
                        None,
                    )
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        // centered like the launcher and settings: the
                        // anchored hang looked off, and the panel is a
                        // destination, not a glance
                        this.toggle_panel(crate::panel::PanelKind::Updates, cx)
                    }))
                    .into_any_element(),
                )
            }
            WidgetKind::Nostr => {
                // The signer's tell: the pending count beside the locked
                // shield, quiet when the queue is empty.
                let pending = self.nostr.read(cx).prompts.len();
                let text = (pending > 0).then(|| pending.to_string());
                let color = if pending > 0 {
                    crate::theme::current().accent
                } else {
                    crate::theme::current().text
                };
                // live tooltip: re-reads the state each time it renders
                let nostr = self.nostr.clone();
                let tooltip = move |_: &SysMon, cx: &App| {
                    let pending = nostr.read(cx).prompts.len();
                    format!("Nostr Signer: {pending} pending").into()
                };
                Some(
                    sys_widget(
                        kind,
                        widget.mode,
                        text,
                        color,
                        tooltip,
                        widget_icon(kind),
                        tooltips_on,
                        self.sysmon.clone(),
                        None,
                    )
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_panel(crate::panel::PanelKind::Nostr, cx)
                    }))
                    .into_any_element(),
                )
            }
            WidgetKind::Tray => {
                // borrowed, not copied: the item list is stable between
                // polls and the render only reads it
                let items = self.tray.read(cx).items();
                if items.is_empty() {
                    return None;
                }
                Some(
                    div()
                        .id("widget-tray")
                        .h_full()
                        .flex()
                        .items_center()
                        .px(px(BUTTON_ROOM - 1.))
                        .children(items.iter().map(|item| tray_icon(item, cx, tooltips_on)))
                        .into_any_element(),
                )
            }
        }
    }

    /// A user-made widget's bar arm: the last read as the label, the
    /// manifest's icon beside it, the manifest's click line behind the
    /// whole thing. An uninstalled id renders nothing (the inert
    /// placement riding in the config); an empty read hides; a stale
    /// read dims and tells the truth in the tooltip. The mode pills
    /// apply as they do for built-ins, the manifest's icon being
    /// optional.
    fn render_custom(
        &self,
        widget: &WidgetConfig,
        cx: &Context<Self>,
        tooltips_on: bool,
    ) -> Option<AnyElement> {
        let id = widget.kind.custom()?.to_string();
        // clone the snapshot out: the read guard borrows cx, and the
        // element build below wants it
        let (manifest, read) = {
            let state = self.widgets.read(cx);
            let manifest = state.widgets().iter().find(|w| w.id == id)?.clone();
            (manifest, state.read(&id)?.clone())
        };
        let text = read.text.clone()?;
        let color = if read.stale {
            crate::theme::current().text_dim
        } else {
            crate::theme::current().text
        };
        let mut tooltip = read.tooltip.clone().unwrap_or(manifest.label.clone());
        if read.stale {
            tooltip = format!("{tooltip} (stale: the source failed)");
        }

        let icon = manifest.icon.as_ref().and_then(|icon| {
            let key = crate::widgets::icon_key(icon, &manifest.dir);
            // an svg rides the tint pipeline (the glyph pipeline the
            // built-in icons share); a raster paints full color
            crate::imaging::resolve_svg(&key).or_else(|| crate::imaging::resolve(&key, 16))
        });

        let element_id = SharedString::from(format!("widget-{}", widget.kind.key()));
        let area = if manifest.click.is_some() {
            bar_button(element_id)
        } else {
            bar_area(element_id)
        };
        let element = area
            .flex_shrink(1.)
            .gap_1()
            .when(tooltips_on, |el| {
                el.tooltip(text_tooltip(SharedString::from(tooltip)))
            })
            .when(widget.mode != WidgetMode::Text, |el| match &icon {
                Some(icon) => el.child(match &**icon {
                    crate::imaging::IconImage::Raster(raster) => {
                        img(gpui::ImageSource::Render(raster.clone()))
                            .size(px(16.))
                            .into_any_element()
                    }
                    crate::imaging::IconImage::Svg(bytes) => svg()
                        .data(bytes)
                        .size(px(16.))
                        // the sys widgets tint their icons with the
                        // widget color; an untinted svg inherits
                        // whatever ambient color is lying around
                        .text_color(rgb(color))
                        .into_any_element(),
                }),
                None => el,
            })
            .when(widget.mode != WidgetMode::Icon, |el| {
                // the same fixed 16px text box the sys widgets use:
                // custom and built-in text stand the same height in one
                // bar, and a script's long line truncates like theirs
                el.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .h(px(16.))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(design::TEXT_BODY))
                                .text_color(rgb(color))
                                .truncate()
                                .child(text),
                        ),
                )
            })
            .when(manifest.click.is_some(), {
                let id = id.clone();
                move |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.widgets.update(cx, |state, _| state.click(&id));
                    }))
                }
            });
        Some(element.into_any_element())
    }
}

/// The letter that stands in for a tray app's icon.
fn first_letter(title: &str, tooltip: &str) -> String {
    title
        .chars()
        .chain(tooltip.chars())
        .find(|letter| letter.is_alphanumeric())
        .map_or("?".to_string(), |letter| letter.to_uppercase().collect())
}

/// The workspace `steps` after the focused one, stopping at the ends.
/// None when that is where it already is.
/// The display whose workspaces a bar shows: its own, so that a click
/// or a scroll there never sends focus, and the pointer with it, to
/// another display. A compositor that names its displays differently
/// from the bar falls back to the focused display.
fn workspace_output<'a>(niri: &'a crate::session::SessionState, own: &'a str) -> &'a str {
    if niri.workspaces_on(own).is_empty() {
        niri.focused_output().unwrap_or(own)
    } else {
        own
    }
}

/// The workspace `steps` along from the one showing on these
/// workspaces' display.
fn workspace_after(workspaces: &[&crate::session::Workspace], steps: i32) -> Option<u64> {
    let from = workspaces
        .iter()
        .position(|workspace| workspace.is_active)?;
    let last = workspaces.len() as i32 - 1;
    let to = (from as i32 + steps).clamp(0, last) as usize;
    (to != from).then(|| workspaces[to].id)
}

/// One tray item: its icon, tooltip, and clicks. An item with a menu
/// (the DBusMenu most SNI apps actually present) opens the tray menu
/// panel; `ItemIsMenu` marks the menu-first applets whose left click
/// IS the menu. Menuless items keep the classic pair: Activate on the
/// left, SecondaryActivate on the right.
fn tray_icon(
    item: &crate::tray::TrayItem,
    cx: &Context<ShellBar>,
    tooltips_on: bool,
) -> gpui::Stateful<Div> {
    let service = item.service.clone();
    let service_secondary = item.service.clone();
    let has_menu = item.menu_path.is_some();
    let item_is_menu = item.is_menu;
    let tooltip = item.tooltip.clone().into();
    bar_button(gpui::SharedString::from(format!("tray-{}", item.service)))
        // these are closer together
        .px(px(3.))
        .when(tooltips_on, |el| el.tooltip(text_tooltip(tooltip)))
        .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
            let x = f32::from(event.position().x);
            if has_menu && item_is_menu {
                this.toggle_tray_menu(&service, x, cx);
            } else {
                let y = f32::from(event.position().y) as i32;
                this.tray.read(cx).activate(&service, x as i32, y);
            }
        }))
        .on_aux_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
            // aux clicks cover middle and right; only right means
            // SecondaryActivate (or the item's menu, when it has one)
            if !matches!(
                event,
                gpui::ClickEvent::Mouse(event) if event.down.button == gpui::MouseButton::Right
            ) {
                return;
            }
            let x = f32::from(event.position().x);
            let (ix, y) = (x as i32, f32::from(event.position().y) as i32);
            if has_menu {
                this.toggle_tray_menu(&service_secondary, x, cx);
            } else {
                this.tray
                    .read(cx)
                    .secondary_activate(&service_secondary, ix, y);
            }
        }))
        .child(match &item.icon {
            Some(crate::imaging::IconImage::Raster(raster)) => {
                img(gpui::ImageSource::Render(raster.clone()))
                    .size(px(16.))
                    .into_any_element()
            }
            Some(crate::imaging::IconImage::Svg(bytes)) => {
                svg().data(bytes).size(px(16.)).into_any_element()
            }
            // no picture of any kind: its first letter
            None => div()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .bg(rgb(crate::theme::current().surface))
                .text_size(px(design::TEXT_LABEL))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(crate::theme::current().text))
                .child(first_letter(&item.title, &item.tooltip))
                .into_any_element(),
        })
}

enum WidgetIcon {
    Path(&'static str),
    Data(std::sync::Arc<[u8]>),
}

/// Registry → renderable icon. `Generated` icons resolve at their arm (they
/// need the widget's snapshot data); asset paths resolve here, once.
/// The status button's network icon and its color. Wi-Fi switched off
/// on purpose is dim, and being offline otherwise is the alarm color.
fn network_glyph(network: &crate::sysmon::NetworkState) -> (&'static str, u32) {
    let theme = crate::theme::current();
    match (network.online, network.wifi, network.wifi_enabled) {
        (true, true, _) => ("icons/wifi.svg", theme.text),
        (true, false, _) => ("icons/wired.svg", theme.text),
        (false, _, true) => ("icons/wifi-off.svg", crate::theme::URGENT),
        (false, _, false) => ("icons/wifi-off.svg", theme.text_dim),
    }
}

/// When Keep awake ends, while it is on.
fn awake_status(cx: &App) -> Option<String> {
    let awake = crate::keep_awake::shared(cx)?;
    let awake = awake.read(cx);
    awake
        .is_on()
        .then(|| awake.status(crate::panel::twelve_hour(cx)))
}

fn awake_icon() -> gpui::Svg {
    svg()
        .path("icons/cup.svg")
        .size(px(16.))
        .flex_none()
        .text_color(rgb(crate::theme::current().accent))
}

fn awake_tooltip(text: String, cx: &App) -> String {
    match awake_status(cx) {
        Some(status) => format!("{text}\nKeep awake: {status}"),
        None => text,
    }
}

/// What the status button's icons mean, in words, one to a line.
fn status_tooltip(sysmon: &SysMon) -> String {
    let mut lines = Vec::new();
    if let Some(network) = &sysmon.network {
        lines.push(
            match (network.online, network.wifi, network.ssid.as_deref()) {
                (false, ..) if !network.wifi_enabled => "Wi-Fi: off".to_string(),
                (false, ..) => "Network: offline".to_string(),
                (true, true, Some(ssid)) if !ssid.is_empty() => format!("Wi-Fi: {ssid}"),
                (true, true, _) => "Wi-Fi: connected".to_string(),
                (true, false, _) => "Ethernet: connected".to_string(),
            },
        );
    }
    if let Some(volume) = sysmon.volume {
        lines.push(if volume.muted {
            "Volume: muted".to_string()
        } else {
            format!("Volume: {}%", volume.percent)
        });
    }
    if let Some(battery) = sysmon.battery {
        let charging = if battery.charging { " (charging)" } else { "" };
        lines.push(format!("Battery: {}%{charging}", battery.percent.min(100)));
    }
    if lines.is_empty() {
        lines.push("Quick settings".to_string());
    }
    lines.join("\n")
}

fn widget_icon(kind: WidgetKind) -> Option<WidgetIcon> {
    match kind.spec().icon {
        None | Some(WidgetIconSpec::Generated) => None,
        Some(WidgetIconSpec::Path(path)) => Some(WidgetIcon::Path(path)),
    }
}

/// The battery glyph cache: the level moves one point at a time and
/// the shape only changes at thresholds, so each (percent, charging,
/// on-ac) triple is rendered once and re-parsed never. The keys are
/// bounded (101 x 2 x 2); a full map is smaller than one frame's
/// string churn.
pub(crate) fn battery_icon_svg(percent: u8, charging: bool, on_ac: bool) -> std::sync::Arc<[u8]> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(u8, bool, bool), std::sync::Arc<[u8]>>>,
    > = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut cache = cache.lock().expect("battery glyph cache");
    cache
        .entry((percent, charging, on_ac))
        .or_insert_with(|| render_battery_svg(percent, charging, on_ac))
        .clone()
}

/// Pure core of [`battery_icon_svg`]: the traditional narrow glyph
/// (body x 6..18, like the original): it is not a feather icon, it is
/// a battery, and the level readout inside is what carries the
/// meaning. Level fills the body interior (y 7..19) in steps; while
/// charging the interior is full with a bolt cut out of it; on AC
/// (held at threshold) it also shows full.
fn render_battery_svg(percent: u8, charging: bool, on_ac: bool) -> std::sync::Arc<[u8]> {
    let level = (percent.min(100) as f32) / 100. * 12.;
    let y = 19. - level;
    let fill = if charging || on_ac {
        r#"<path fill-rule="evenodd" d="M8 7h8v12H8z M12.9 7.5 9.9 13.2h2L11 18.5l3.7-6.2h-2.1l2-4.8z"/>"#.to_string()
    } else {
        format!(r#"<rect x="8" y="{y}" width="8" height="{level}" rx="1"/>"#)
    };
    let svg = format!(
        r#"<svg viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><g fill="currentColor"><rect x="9.5" y="2" width="5" height="2.5" rx="1"/><path fill-rule="evenodd" d="M8 5h8a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2zm0 2h8v12H8z"/>{fill}</g></svg>"#
    );
    svg.into_bytes().into()
}

/// The space on each side of a widget's contents, which is part of the
/// widget: half the gap between two, so neighbors meet. (Negative
/// margins would do it too, but gpui then measures the row as empty.)
const BUTTON_ROOM: f32 = design::SPACE_MD / 2.;

/// Something to click on the bar. It is as tall as the bar, so a click
/// at the very edge of the screen still lands on it, and its highlight
/// shows behind its contents.
fn bar_button(id: impl Into<gpui::ElementId>) -> gpui::Stateful<Div> {
    bar_area(id).cursor_pointer().group(BUTTON).child(Highlight)
}

/// The same space, for something there is no need to click.
fn bar_area(id: impl Into<gpui::ElementId>) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h_full()
        .flex()
        .flex_none()
        .items_center()
        .px(px(BUTTON_ROOM))
}

const BUTTON: &str = "bar-button";

/// The Status widget's background, lighter under the pointer (see
/// [`Highlight`]).
#[derive(IntoElement)]
struct StatusPill {
    height: f32,
    contents: Vec<AnyElement>,
}

impl gpui::RenderOnce for StatusPill {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let theme = crate::theme::current();
        div()
            .h(px(self.height))
            .px(px(design::SPACE_MD))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded_full()
            .bg(rgb(theme.surface))
            .when(window.is_window_hovered(), |el| {
                el.group_hover(BUTTON, move |el| el.bg(rgb(theme.surface_hover)))
            })
            .children(self.contents)
    }
}

/// What shows behind a [`bar_button`] under the pointer. It asks the
/// window first: gpui keeps the last position after the pointer
/// leaves the bar, which would leave this showing.
#[derive(IntoElement)]
struct Highlight;

impl gpui::RenderOnce for Highlight {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let color = rgba((crate::theme::current().surface << 8) | 0xb0);
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(px(4.))
            .bottom(px(4.))
            .flex()
            .items_center()
            .child(
                div()
                    .w_full()
                    .h(px(28.))
                    .max_h_full()
                    .rounded_full()
                    .when(window.is_window_hovered(), |el| {
                        el.group_hover(BUTTON, move |el| el.bg(color))
                    }),
            )
    }
}

fn sys_widget(
    kind: WidgetKind,
    mode: WidgetMode,
    text: Option<String>,
    color: u32,
    tooltip: impl Fn(&SysMon, &App) -> SharedString + 'static,
    icon: Option<WidgetIcon>,
    tooltips_on: bool,
    sysmon: Entity<SysMon>,
    extra: Option<gpui::Stateful<Div>>,
) -> gpui::Stateful<Div> {
    let text = text.filter(|text| mode != WidgetMode::Icon && !text.is_empty());
    bar_button(SharedString::from(format!("widget-{kind:?}")))
        .flex_shrink(1.)
        .gap_1()
        .when(tooltips_on, |el| el.tooltip(live_tooltip(sysmon, tooltip)))
        .when(mode != WidgetMode::Text, |el| match icon {
            Some(icon) => {
                let icon_element = match icon {
                    WidgetIcon::Path(path) => svg().path(path).size(px(16.)),
                    WidgetIcon::Data(bytes) => svg().data(&bytes).size(px(16.)),
                };
                // the text gives way on a crowded bar, never the icon:
                // one squeezed to nothing cannot be drawn
                el.child(icon_element.flex_none().text_color(rgb(color)))
            }
            None => el,
        })
        .when_some(extra, |el, extra| el.child(extra))
        // with nothing to say (no count, no name) there is no box: an
        // empty one would still take the gap, off-centering the icon
        .when_some(text, |el, text| {
            el.child(
                // a fixed 16px box with the text centered in it: the
                // widget's text stands the same height as its icons
                // and rides the vertical middle, not the baseline
                div()
                    // long values (a media title, a widget script's
                    // line, an ssid) ellipsize inside the section
                    // instead of shoving neighbors off the bar, exactly
                    // as the window title truncates
                    .min_w_0()
                    .overflow_hidden()
                    .h(px(16.))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(design::TEXT_BODY))
                            .text_color(rgb(color))
                            .truncate()
                            .child(text),
                    ),
            )
        })
}

/// Whether a widget's text says something is wrong, so it stays on a
/// crowded bar. The colors beside the text follow the same limits.
fn needs_attention(kind: WidgetKind, sysmon: &SysMon) -> bool {
    match kind {
        WidgetKind::Temp => sysmon.temp.is_some_and(|temp| temp >= 85),
        WidgetKind::Disk => sysmon.disk.as_ref().is_some_and(|disk| disk.percent >= 90),
        WidgetKind::Volume => sysmon.volume.is_some_and(|volume| volume.muted),
        WidgetKind::Mic => sysmon.mic.is_some_and(|mic| mic.muted),
        WidgetKind::Internet => sysmon.network.as_ref().is_some_and(|net| !net.online),
        WidgetKind::Battery => sysmon
            .battery
            .is_some_and(|battery| battery.percent <= 15 && !battery.on_ac),
        _ => false,
    }
}

/// The media widget's button, showing what a click does. Its clicks
/// stop here, even when the player cannot play or pause: the widget
/// under it opens the panel.
fn media_button(playing: bool, enabled: bool, cx: &Context<ShellBar>) -> gpui::Stateful<Div> {
    let theme = crate::theme::current();
    div()
        .id("media-play-pause")
        .size(px(24.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(theme.surface))
        .when(enabled, |el| el.hover(|el| el.bg(rgb(theme.surface_hover))))
        .when(!enabled, |el| el.cursor_default().opacity(0.4))
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            if enabled {
                this.sysmon.update(cx, |sysmon, cx| {
                    sysmon.request_media(crate::media::MediaAct::PlayPause, cx)
                });
            }
        }))
        .child(
            svg()
                .path(if playing {
                    "icons/pause.svg"
                } else {
                    "icons/play.svg"
                })
                .size(px(14.))
                .flex_none()
                .text_color(rgb(theme.accent)),
        )
}

fn workspaces_widget(
    items: &[WorkspaceItem],
    mode: WidgetMode,
    output: &str,
    cx: &Context<ShellBar>,
    tooltips_on: bool,
) -> Div {
    // the tooltip tells of the right-click only where it names
    let can_name = tooltips_on && crate::session::can_name_workspaces();
    div()
        .h_full()
        .flex()
        .flex_row()
        .items_center()
        .px(px(BUTTON_ROOM - 2.))
        .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
            let steps = this.scroll.take(
                WidgetKind::Workspaces,
                event.delta,
                Swipe::Once,
                Instant::now(),
            );
            let niri = this.niri.read(cx);
            let output = workspace_output(niri, &this.output);
            // up is a step up the list
            let target = workspace_after(&niri.workspaces_on(output), -steps);
            if let Some(id) = target {
                cx.background_spawn(async move {
                    if let Err(err) = crate::session::focus_workspace(id) {
                        error!("focus-workspace failed: {err:#}");
                    }
                })
                .detach();
            }
        }))
        .children(items.iter().map(|workspace| {
            let workspace_id = workspace.id;
            // where the button is, for a right-click while a panel's
            // scrim covers the bar
            let spot = {
                let output = output.to_string();
                let target = workspace.target.clone();
                gpui::canvas(
                    move |bounds, _, cx| {
                        if cx.has_global::<crate::panel::PanelHost>() {
                            cx.global_mut::<crate::panel::PanelHost>().place_workspace(
                                &output,
                                f32::from(bounds.left()),
                                f32::from(bounds.right()),
                                target.clone(),
                            );
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full()
            };
            // the workspace showing on a display without focus
            let showing = !workspace.focused && workspace.active && !workspace.urgent;
            // spacing is the section's gap, nothing per-widget: one
            // source of truth, so inter-widget rhythm cannot drift
            let area = if workspace.focused {
                bar_area(workspace.id)
            } else {
                bar_button(workspace.id)
            };
            let target = workspace.target.clone();
            // the icon wears the label's color, whatever the state
            let theme = crate::theme::current();
            let fg = if workspace.focused {
                theme.accent_text
            } else if showing || workspace.active && !workspace.urgent {
                theme.text
            } else if workspace.urgent {
                crate::theme::URGENT
            } else {
                theme.text_dim
            };
            // Icon mode shows the name only where there is no icon, and
            // so does a workspace chosen to show only its icon
            let show_label =
                workspace.icon.is_none() || mode != WidgetMode::Icon && !workspace.icon_only;
            area
                // these are closer together
                .px(px(2.))
                .relative()
                .child(spot)
                // a right-click names it, where the compositor can
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                        if !crate::session::can_name_workspaces() {
                            return;
                        }
                        cx.stop_propagation();
                        cx.global_mut::<crate::panel::PanelHost>()
                            .set_workspace_name(Some(target.clone()));
                        this.toggle_panel_anchored(
                            crate::panel::PanelKind::WorkspaceName,
                            f32::from(event.position.x),
                            cx,
                        );
                    }),
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.background_spawn(async move {
                        if let Err(err) = crate::session::focus_workspace(workspace_id) {
                            error!("focus-workspace failed: {err:#}");
                        }
                    })
                    .detach();
                }))
                .when(tooltips_on, |el| {
                    let hint = match (can_name, &workspace.target.name) {
                        (false, _) => String::new(),
                        (true, Some(_)) => ". Right-click to rename it".to_string(),
                        (true, None) => ". Right-click to name it".to_string(),
                    };
                    el.tooltip(text_tooltip(
                        format!("Switch to workspace {}{hint}", workspace.label).into(),
                    ))
                })
                .child(
                    // the wide oval is only drawn on the focused workspace;
                    // the rest stay compact
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .py_0p5()
                        .text_size(px(design::TEXT_BODY))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .h(px(20.))
                        .when(workspace.focused, |el| {
                            el.min_w(px(32.))
                                .px_2()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .rounded_full()
                                .bg(rgb(crate::theme::current().accent))
                                .text_color(rgb(crate::theme::current().accent_text))
                        })
                        // the same shape, in the quiet surface color
                        .when(showing, |el| {
                            el.min_w(px(32.))
                                .px_2()
                                .rounded_full()
                                .bg(rgb(crate::theme::current().surface))
                                .text_color(rgb(crate::theme::current().text))
                        })
                        .when(!workspace.focused && !showing, |el| {
                            el.px_1().text_color(if workspace.urgent {
                                rgb(crate::theme::URGENT)
                            } else if workspace.active {
                                rgb(crate::theme::current().text)
                            } else {
                                rgb(crate::theme::current().text_dim)
                            })
                        })
                        .gap(px(5.))
                        .when_some(workspace.icon, |el, icon| {
                            el.child(
                                svg()
                                    .path(icon)
                                    .flex_none()
                                    .size(px(14.))
                                    .text_color(rgb(fg)),
                            )
                        })
                        .when(show_label, |el| el.child(workspace.label.clone()))
                        // the dock's mark: a window there wants attention
                        .when(workspace.urgent, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    // clear of the number
                                    .top(px(0.))
                                    .right(px(-3.))
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(rgb(crate::theme::URGENT)),
                            )
                        }),
                )
        }))
}

fn window_title_widget(title: &str, tooltips_on: bool) -> gpui::Stateful<Div> {
    bar_area("widget-window-title")
        // long before anything else does
        .flex_shrink(1000.)
        .min_w_0()
        .when(tooltips_on, |el| el.tooltip(text_tooltip(title.into())))
        .child(
            // a 16px box with the text centered, like every widget's text
            div()
                .min_w_0()
                .overflow_hidden()
                .h(px(16.))
                .flex()
                .items_center()
                .text_size(px(design::TEXT_BODY))
                .text_color(rgb(crate::theme::current().text))
                .child(div().truncate().child(title.to_string())),
        )
}

fn recording_indicator(
    rec: &RecordingState,
    cx: &Context<ShellBar>,
    tooltips_on: bool,
) -> gpui::Stateful<Div> {
    let mins = rec.elapsed_secs / 60;
    let secs = rec.elapsed_secs % 60;
    bar_button("recording-indicator")
        .gap_1()
        .px(px(BUTTON_ROOM + 4.))
        .when(tooltips_on, |el| {
            el.tooltip(text_tooltip("Screen recording: click to stop".into()))
        })
        .on_click(cx.listener(|_, _, _, cx| {
            cx.background_spawn(async move {
                if let Err(err) = std::process::Command::new("pkill")
                    .args(["-INT", "-x", "wf-recorder"])
                    .output()
                {
                    error!("stopping recorder failed: {err:#}");
                }
            })
            .detach();
        }))
        .child(
            div()
                .size(px(8.))
                .rounded_full()
                .bg(rgb(crate::theme::URGENT)),
        )
        .child(
            div()
                .h(px(16.))
                .flex()
                .items_center()
                .text_size(px(design::TEXT_BODY))
                .text_color(rgb(crate::theme::URGENT))
                .child(format!("{mins}:{secs:02}")),
        )
}

/// The sharing indicator's inputs, or None when nothing is streaming:
/// the casts plus a human phrase for what they point at (output name,
/// window title resolved against the session mirror).
fn sharing_state(bar: &ShellBar, cx: &App) -> Option<(Vec<Cast>, String)> {
    let niri = bar.niri.read(cx);
    let casts = niri.casts();
    if casts.is_empty() {
        return None;
    }
    let what = casts
        .iter()
        .map(|cast| match &cast.target {
            CastTarget::Output { name } => format!("output {name}"),
            CastTarget::Window { id } => niri
                .windows()
                .into_iter()
                .find(|window| window.id == *id)
                .and_then(|window| window.title.clone())
                .unwrap_or_else(|| format!("window {id}")),
            CastTarget::Nothing {} => "starting".to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some((casts, what))
}

/// The screen-sharing indicator: an amber dot beside the text of what
/// is being shared, click to stop. Distinct from the recording dot on
/// purpose: a wf-recorder and a browser share can run at once, and
/// their stops are different actions.
fn sharing_indicator(
    casts: &[Cast],
    what: &str,
    cx: &Context<ShellBar>,
    tooltips_on: bool,
) -> gpui::Stateful<Div> {
    // Dedup: one session can carry several streams, and a single stop
    // ends them all. Only PipeWire sessions accept a stop; a
    // wlr-screencopy consumer owns its stream, so the click sends what
    // niri accepts and no more.
    let mut sessions: Vec<u64> = casts
        .iter()
        .filter(|cast| cast.kind.stoppable())
        .map(|cast| cast.session_id)
        .collect();
    sessions.sort_unstable();
    sessions.dedup();
    // the listener is an Fn (a click can happen again), so the list
    // rides an Rc and each click clones it into its spawn
    let sessions = Rc::new(sessions);
    let paused = casts.iter().any(|cast| !cast.is_active);
    let tooltip = if paused {
        "Screen sharing (paused): click to stop"
    } else {
        "Screen sharing: click to stop"
    };
    bar_button("sharing-indicator")
        .gap_1()
        .px(px(BUTTON_ROOM + 4.))
        .when(tooltips_on, |el| el.tooltip(text_tooltip(tooltip.into())))
        .on_click(cx.listener({
            let sessions = sessions.clone();
            move |_, _, _, cx| {
                let sessions = sessions.as_ref().clone();
                cx.background_spawn(async move {
                    for session_id in sessions {
                        if let Err(err) = crate::niri::stop_cast(session_id) {
                            error!("stopping screencast session {session_id} failed: {err:#}");
                        }
                    }
                })
                .detach();
            }
        }))
        .child(
            div()
                .size(px(8.))
                .rounded_full()
                .bg(rgb(crate::theme::SHARING)),
        )
        .child(
            div()
                .h(px(16.))
                .flex()
                .items_center()
                .text_size(px(design::TEXT_BODY))
                .text_color(rgb(crate::theme::SHARING))
                .child(what.to_string()),
        )
}

fn quick_settings_button(cx: &Context<ShellBar>, tooltips_on: bool) -> gpui::Stateful<Div> {
    bar_button("quick-settings-button")
        .when(tooltips_on, |el| {
            el.tooltip(text_tooltip(
                awake_tooltip("Quick settings".into(), cx).into(),
            ))
        })
        // centered, as Settings is: one opens the other
        .on_click(cx.listener(|this, _, _, cx| {
            this.toggle_panel(crate::panel::PanelKind::QuickSettings, cx)
        }))
        .when(awake_status(cx).is_some(), |el| {
            el.gap(px(design::SPACE_SM)).child(awake_icon())
        })
        .child(
            svg()
                .path("icons/sliders.svg")
                .size(px(16.))
                .text_color(rgb(crate::theme::current().text)),
        )
}

/// The Kuma Updates widget's tooltip: what waits, release first.
fn updates_tooltip(state: &crate::updates::UpdatesState) -> String {
    if state.staged.is_none() && !state.firmware_waiting().is_empty() {
        return "Kuma Updates: restart to use the new firmware".to_string();
    }
    if let Some(staged) = &state.staged {
        return match (staged.job, &staged.version) {
            (crate::updates::Job::Release, Some(v)) => {
                format!("Kuma Updates: kumaOS {v} is ready, restart to use it")
            }
            _ => "Kuma Updates: restart to use the update".to_string(),
        };
    }
    let mut parts = Vec::new();
    if state.release_behind() {
        let latest = state.release.as_ref().and_then(|r| r.latest.as_deref());
        parts.push(match latest {
            Some(v) => format!("kumaOS {v} is out"),
            None => "a new kumaOS release is out".to_string(),
        });
    }
    match (state.updates.len(), state.security) {
        (0, _) => {}
        (n, 0) => parts.push(format!("{n} Fedora updates")),
        (n, s) => parts.push(format!("{n} Fedora updates ({s} security)")),
    }
    match state.waiting.len() {
        0 => {}
        1 => parts.push("1 setting to add".to_string()),
        n => parts.push(format!("{n} settings to add")),
    }
    match state.firmware_count() {
        0 => {}
        1 => parts.push("1 firmware update".to_string()),
        n => parts.push(format!("{n} firmware updates")),
    }
    if parts.is_empty() {
        return if state.stale {
            "Kuma Updates: the last check failed".to_string()
        } else {
            "Kuma Updates: everything is current".to_string()
        };
    }
    format!("Kuma Updates: {}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::{TOOLTIP_ROOM, first_letter, space_off_bar, workspace_after, workspace_output};
    use crate::session::Workspace;

    #[test]
    fn scrolling_stops_at_the_first_and_last_workspace() {
        let workspace = |id, is_active| -> Workspace {
            serde_json::from_value(serde_json::json!({"id": id, "is_active": is_active})).unwrap()
        };
        let all = [workspace(7, false), workspace(8, true), workspace(9, false)];
        let all: Vec<&Workspace> = all.iter().collect();
        assert_eq!(workspace_after(&all, 1), Some(9));
        assert_eq!(workspace_after(&all, -1), Some(7));
        assert_eq!(workspace_after(&all, 5), Some(9));
        assert_eq!(workspace_after(&all, 0), None);
        assert_eq!(workspace_after(&all[1..], -1), None);
        // none of these is showing
        assert_eq!(workspace_after(&all[..1], 1), None);
        assert_eq!(workspace_after(&[], 1), None);
    }

    #[test]
    fn each_bar_shows_its_own_displays_workspaces() {
        let workspace = |id, output: &str, focused| -> Workspace {
            serde_json::from_value(serde_json::json!({
                "id": id, "idx": 1, "output": output, "is_active": true, "is_focused": focused,
            }))
            .unwrap()
        };
        let mut niri = crate::session::SessionState::default();
        niri.apply(crate::session::SessionEvent::Workspaces(vec![
            workspace(1, "eDP-1", true),
            workspace(2, "DP-8", false),
        ]));
        // the focus is on the laptop, and the Acer's bar still shows the Acer's
        assert_eq!(workspace_output(&niri, "DP-8"), "DP-8");
        assert_eq!(workspace_output(&niri, "eDP-1"), "eDP-1");
        // a bar the compositor names differently shows the focused display's
        assert_eq!(workspace_output(&niri, "display-3"), "eDP-1");
    }

    #[test]
    fn tooltips_stay_off_the_bar() {
        // a 36px bar at the top: 4px under it, from anywhere on it
        let height = TOOLTIP_ROOM + 36.;
        assert_eq!(space_off_bar(0., height), (40., 0.));
        assert_eq!(space_off_bar(35., height), (5., 0.));
        // and at the bottom, 4px above it
        assert_eq!(space_off_bar(TOOLTIP_ROOM, height), (0., 4.));
        assert_eq!(space_off_bar(TOOLTIP_ROOM + 35., height), (0., 39.));
    }

    #[test]
    fn a_tray_app_without_a_picture_has_a_letter() {
        assert_eq!(first_letter("noscat", ""), "N");
        assert_eq!(first_letter("", "(élan)"), "É");
        assert_eq!(first_letter("", ""), "?");
    }
}

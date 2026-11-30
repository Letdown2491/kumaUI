use kuma_platform::design;
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use gpui::{
    Context, Div, DragMoveEvent, Entity, FocusHandle, ObjectFit, Render, RenderImage, SharedString,
    Window, div, img, prelude::*, px, rgb, rgba,
};

use crate::panel::PanelGeometry;
use crate::panel_kit::{self as kit, ButtonVariant};
use crate::settings::{
    BarAlign, BarPosition, BarRadius, BarWidth, Corner, SECTIONS, Section, Settings, WidgetMode,
};

const HEIGHTS: [f32; 6] = [24., 28., 32., 36., 40., 48.];
const OFFSETS: [f32; 5] = [0., 4., 8., 12., 16.];
const WIDTHS: [BarWidth; 4] = [
    BarWidth::Full,
    BarWidth::ThreeQuarter,
    BarWidth::TwoThirds,
    BarWidth::Half,
];
const ALIGNS: [BarAlign; 3] = [BarAlign::Left, BarAlign::Center, BarAlign::Right];
const POSITIONS: [BarPosition; 2] = [BarPosition::Top, BarPosition::Bottom];
const RADII: [BarRadius; 5] = [
    BarRadius::None,
    BarRadius::Sm,
    BarRadius::Md,
    BarRadius::Lg,
    BarRadius::Xl,
];

async fn pick_folder() -> anyhow::Result<Option<PathBuf>> {
    let files = ashpd::desktop::file_chooser::SelectedFiles::open_file()
        .title("Choose a wallpapers folder")
        .accept_label("Select")
        .directory(true)
        .send()
        .await?
        .response()?;
    let Some(uri) = files.uris().first() else {
        return Ok(None);
    };
    Ok(percent_decode_path(uri.as_str()))
}

fn percent_decode_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    // an authority means a remote host's URI: this page can only show
    // local folders, and the old fallthrough read
    // file://otherhost/wallpapers as the RELATIVE path
    // otherhost/wallpapers, pointing the wallpapers folder wherever
    // that landed
    if uri.starts_with("file://") && !rest.starts_with('/') {
        return None;
    }
    Some(PathBuf::from(kuma_platform::files::percent_decode(
        rest, false,
    )))
}

fn load_thumb(path: PathBuf) -> Option<Arc<RenderImage>> {
    crate::imaging::decode_thumbnail(&path, 240, 160).map(Arc::new)
}

/// The thumbnail decode lane: at most three full-resolution decodes
/// run at once, so opening a large gallery cannot stack a dozen
/// multi-MB decodes into one memory spike. The channel is the token
/// bucket: send while slots are free, receive one back when done.
fn decode_lane() -> &'static (
    smol::channel::Sender<()>,
    smol::channel::Receiver<()>,
) {
    static LANE: std::sync::OnceLock<(
        smol::channel::Sender<()>,
        smol::channel::Receiver<()>,
    )> = std::sync::OnceLock::new();
    LANE.get_or_init(|| smol::channel::bounded(3))
}

/// The rotation choices the backgrounds page offers: off, or minutes.
const ROTATIONS: [u32; 4] = [0, 10, 30, 60];

/// The honest failure line at the top of a page: what broke, in the
/// alarm color, no pretense that nothing happened.
fn error_line(text: &str) -> Div {
    div()
        .px_3p5()
        .py_2()
        .rounded(px(design::RADIUS_INNER))
        .bg(rgb(crate::theme::current().surface))
        .text_size(px(design::TEXT_SMALL))
        .text_color(rgb(crate::theme::URGENT))
        .child(text.to_string())
}

/// The rotation dropdown's words for a transform.
fn transform_label(transform: crate::displays::Transform) -> &'static str {
    use crate::displays::Transform;
    match transform {
        Transform::Normal => "Normal",
        Transform::Rotate90 => "90 degrees",
        Transform::Rotate180 => "180 degrees",
        Transform::Rotate270 => "270 degrees",
        Transform::Flipped => "Flipped",
        Transform::Flipped90 => "Flipped 90 degrees",
        Transform::Flipped180 => "Flipped 180 degrees",
        Transform::Flipped270 => "Flipped 270 degrees",
    }
}

/// One continuous drawer silhouette: concave coves flaring out to the bar at
/// the top, straight sides, convex rounded bottom corners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Bar,
    Widgets,
    Ordering,
    Dock,
    Displays,
    Notifications,
    Idle,
    Backgrounds,
    Weather,
    NightLight,
    About,
}

/// The page the settings panel last showed, on a global because the
/// panel view is rebuilt per open and the memory outlives it.
#[derive(Default)]
struct LastPage(Option<Page>);

impl gpui::Global for LastPage {}

impl Page {
    fn label(self) -> &'static str {
        match self {
            Page::Bar => "Bar",
            Page::Widgets => "Widgets",
            Page::Ordering => "Ordering",
            Page::Dock => "Dock",
            Page::Displays => "Displays",
            Page::Notifications => "Notifications",
            Page::Idle => "Idle",
            Page::Backgrounds => "Wallpapers",
            Page::Weather => "Weather",
            Page::NightLight => "Night Light",
            Page::About => "About",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Bar => "icons/bar.svg",
            Page::Widgets => "icons/widgets.svg",
            Page::Ordering => "icons/order.svg",
            Page::Dock => "icons/dock.svg",
            Page::Displays => "icons/monitor.svg",
            Page::Notifications => "icons/bell.svg",
            Page::Idle => "icons/clock.svg",
            Page::Backgrounds => "icons/image.svg",
            Page::Weather => "icons/cloud.svg",
            Page::NightLight => "icons/moon.svg",
            Page::About => "icons/info.svg",
        }
    }

    /// Its name in `kuma-shell msg settings <page>`. Keybinds hold
    /// these, so a new label leaves them alone.
    pub fn name(self) -> &'static str {
        match self {
            Page::Bar => "bar",
            Page::Widgets => "widgets",
            Page::Ordering => "ordering",
            Page::Dock => "dock",
            Page::Displays => "displays",
            Page::Notifications => "notifications",
            Page::Idle => "idle",
            Page::Backgrounds => "wallpapers",
            Page::Weather => "weather",
            Page::NightLight => "night-light",
            Page::About => "about",
        }
    }

    pub fn named(name: &str) -> Option<Page> {
        Page::ALL.into_iter().find(|page| page.name().eq_ignore_ascii_case(name))
    }

    pub const ALL: [Page; 11] = [
        Page::Bar,
        Page::Widgets,
        Page::Ordering,
        Page::Dock,
        Page::Displays,
        // scripts/memory-probe.sh clicks Wallpapers, the eighth
        Page::Notifications,
        Page::Idle,
        Page::Backgrounds,
        Page::Weather,
        Page::NightLight,
        Page::About,
    ];
}

/// The page the panel shows, or would open on.
fn last_page(cx: &gpui::App) -> Page {
    cx.try_global::<LastPage>().and_then(|last| last.0).unwrap_or(Page::Bar)
}

/// Choose the page. An open panel follows it.
pub fn choose_page(page: Page, cx: &mut gpui::App) {
    cx.set_global(LastPage(Some(page)));
}

/// A keybind's page: open on it, switch to it where the panel already
/// is, or close the panel if it is on it.
pub fn toggle_page(page: Page, cx: &mut gpui::App) {
    let kind = crate::panel::PanelKind::Settings;
    let other = last_page(cx) != page;
    let switch = other && crate::panel::is_open(&kind, cx);
    if other {
        choose_page(page, cx);
    }
    if !switch {
        crate::panel::toggle_panel(kind, cx);
    }
}

/// Where a widget drag would land: before the given index in a section.
type DropTarget = (Section, usize);

/// The project's home, opened by the about page's repo link.
const REPO_URL: &str = "https://github.com/Letdown2491/kumaUI";

/// The bug-report road, opened by the about page's issues link.
const ISSUES_URL: &str = "https://github.com/Letdown2491/kumaUI/issues";

/// The host distro's pretty name, read from os-release at render (a
/// few hundred bytes, only while the page is open): the about page
/// names where the shell actually runs instead of assuming any one
/// distro. None hides the line.
fn distro_name() -> Option<String> {
    let content = std::fs::read_to_string("/etc/os-release").ok()?;
    os_release_name(&content)
}

/// The PRETTY_NAME out of os-release content: quoted, possibly
/// missing, possibly empty.
fn os_release_name(content: &str) -> Option<String> {
    let line = content
        .lines()
        .find(|line| line.starts_with("PRETTY_NAME="))?;
    let name = line["PRETTY_NAME=".len()..].trim().trim_matches('"');
    (!name.is_empty()).then(|| name.to_string())
}

/// The drag payload between widget chips: which widget moves, and
/// where it came from.
#[derive(Clone)]
struct WidgetDrag {
    kind: crate::settings::WidgetRef,
    from: Section,
    index: usize,
}

/// One widgets-page row: customs and built-ins render beside each
/// other. A placement naming a vanished widget is pruned by the
/// runner, so no row exists to render for it.
enum WidgetRow {
    Builtin(crate::settings::WidgetKind),
    Custom(crate::widgets::CustomWidget),
}

/// What follows the cursor during a widget drag: the widget's name.
struct PinDrag {
    id: String,
    label: String,
}

struct WidgetDragGhost {
    label: String,
}

impl Render for WidgetDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgba(crate::theme::current().panel_bg))
            .border_1()
            .border_color(rgb(crate::theme::current().divider))
            .text_size(px(design::TEXT_SMALL))
            .text_color(rgb(crate::theme::current().text))
            .child(self.label.clone())
    }
}

/// The connected screens, by the compositor's names.
fn connected_screens(cx: &gpui::App) -> Vec<String> {
    cx.displays()
        .iter()
        .map(|display| crate::surfaces::display_key(display))
        .collect()
}

/// Which of the idle page's two clocks a numeric edit is driving.
#[derive(Clone, Copy, PartialEq)]
enum EditField {
    Lock,
    ScreenOff,
}

/// Which end of the quiet hours a list edits.
#[derive(Clone, Copy, Debug, PartialEq)]
enum QuietEnd {
    From,
    To,
}

/// The open weather location field: the typed text and its focus.
/// Enter commits the query and starts the resolve.
struct WeatherEdit {
    text: String,
    focus: FocusHandle,
}

/// A location resolve's state: working, or why it failed last try.
enum WeatherResolve {
    Working,
    Failed(String),
}

/// An open idle edit: the digits typed so far and the field's focus.
/// Nothing is written until Enter commits the whole number.
struct NumEdit {
    which: EditField,
    text: String,
    focus: FocusHandle,
}

/// Which half of the window a dropdown edits.
#[derive(Clone, Copy, Debug, PartialEq)]
enum NightField {
    Start,
    End,
}

/// Which of the three dropdowns in a half.
#[derive(Clone, Copy, Debug, PartialEq)]
enum NightPart {
    Hour,
    Minute,
    Meridiem,
}

pub struct SettingsView {
    settings: Entity<Settings>,
    /// The user-made widgets' runner: the custom section of the widgets
    /// page reads its discovery snapshot, and an install landing on
    /// disk re-renders the page through this entity's notify.
    widgets: Entity<crate::widgets::CustomWidgets>,
    focus_handle: FocusHandle,
    geometry: PanelGeometry,
    page: Page,
    /// where a widget drag would land right now, for the insertion line
    drop_preview: Option<DropTarget>,
    thumbs: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    /// the idle field being edited, if any
    num_edit: Option<NumEdit>,
    /// the weather location field, if open, and the resolve's state
    weather_edit: Option<WeatherEdit>,
    weather_resolve: Option<WeatherResolve>,
    /// the open night light dropdown, if any
    night_menu: Option<(NightField, NightPart)>,
    /// the open quiet-hours list, if any
    quiet_menu: Option<QuietEnd>,
    /// The scheduled window the user left behind on the way to
    /// Always, session-only: flipping back to Scheduled restores it
    /// instead of the default span. The config stays clean (its
    /// None/None already means always-on); this is the view's memory,
    /// not a fourth config field.
    night_last_window: Option<(String, String)>,
    /// the Displays page's probe: the outputs as last read, why the
    /// last read failed, and why the last store write failed. The
    /// probe is the page's truth; nothing here lives in kuma.toml.
    displays: Vec<crate::displays::Output>,
    displays_error: Option<String>,
    store_error: Option<String>,
    /// a status niri volunteered for the last apply (an output that
    /// was not connected takes its change when it appears)
    displays_note: Option<String>,
    /// which displays dropdown is open, by control id
    displays_menu: Option<String>,
    /// which output's reset is armed
    displays_arm: Option<String>,
    /// The Dock page's apps and its pins' icons, read when the page is
    /// first shown. None until they are.
    dock_apps: Option<Vec<crate::launcher::AppEntry>>,
    dock_icons: HashMap<String, Option<crate::imaging::IconImage>>,
    dock_scan: Option<gpui::Task<()>>,
    /// the gap a dragged pin would land in
    pin_preview: Option<usize>,
    /// whether a probe has landed once; gates the "no displays" state
    /// so a fresh panel never lies before its first read
    displays_probed: bool,
}

impl SettingsView {
    pub fn new(
        settings: Entity<Settings>,
        widgets: Entity<crate::widgets::CustomWidgets>,
        window: &mut Window,
        cx: &mut Context<Self>,
        geometry: PanelGeometry,
    ) -> Self {
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        cx.observe(&widgets, |_, _, cx| cx.notify()).detach();
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        cx.observe_global::<LastPage>(|this, cx| this.page_chosen(cx)).detach();
        let view = Self {
            settings,
            widgets,
            focus_handle,
            geometry,
            // reopen on the page a person left: the panel view is
            // rebuilt per open, the memory outlives it (the nostr
            // panel remembers its tab the same way)
            page: last_page(cx),
            drop_preview: None,
            thumbs: HashMap::new(),
            num_edit: None,
            weather_edit: None,
            weather_resolve: None,
            night_menu: None,
            quiet_menu: None,
            night_last_window: None,
            displays: Vec::new(),
            displays_error: None,
            store_error: None,
            displays_note: None,
            displays_menu: None,
            displays_arm: None,
            dock_apps: None,
            dock_icons: HashMap::new(),
            dock_scan: None,
            pin_preview: None,
            displays_probed: false,
        };
        // the displays probe: a 2s tick for the panel's lifetime that
        // reads only while the Displays page is open (niri's event
        // stream has no output events, so the page polls instead), and
        // dies with the view when the panel closes
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(2))
                    .await;
                let wanted = this
                    .update(cx, |this, _| {
                        this.page == Page::Displays && crate::displays::available()
                    })
                    .unwrap_or(false);
                if !wanted {
                    continue;
                }
                let result = cx.background_spawn(async move { crate::displays::probe() }).await;
                let _ = this.update(cx, |this, cx| this.take_probe(result, cx));
            }
        })
        .detach();
        view
    }

    fn page_chosen(&mut self, cx: &mut Context<Self>) {
        self.page = last_page(cx);
        // the memory probe waits for this line
        log::info!("settings page: {}", self.page.label());
        if self.page == Page::Displays {
            // the page's first truth arrives right now, not on the
            // next tick
            self.probe_soon(cx);
        }
        cx.notify();
    }

    fn segmented<T: Copy + PartialEq + std::fmt::Debug + 'static>(
        &self,
        id: &str,
        options: &[T],
        current: T,
        label_of: impl Fn(T) -> String,
        on_pick: impl Fn(&mut Settings, T, &mut gpui::Context<Settings>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        self.segmented_except(id, options, current, None, label_of, on_pick, cx)
    }

    /// `segmented`, with one option that cannot be picked.
    #[allow(clippy::too_many_arguments)]
    fn segmented_except<T: Copy + PartialEq + std::fmt::Debug + 'static>(
        &self,
        id: &str,
        options: &[T],
        current: T,
        unavailable: Option<T>,
        label_of: impl Fn(T) -> String,
        on_pick: impl Fn(&mut Settings, T, &mut gpui::Context<Settings>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id(SharedString::from(format!("seg-{id}")))
            .flex()
            .gap_0p5()
            .p_0p5()
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(crate::theme::current().inset))
            .children(options.iter().map(|&option| {
                let active = option == current;
                let on_pick = on_pick.clone();
                let segment = div()
                    .id(SharedString::from(format!("seg-{id}-{option:?}")))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_size(px(design::TEXT_SMALL))
                    .bg(rgb(if active { crate::theme::current().accent } else { crate::theme::current().inset }))
                    .text_color(rgb(if active { crate::theme::current().accent_text } else { crate::theme::current().text_dim }))
                    .child(label_of(option));
                if unavailable == Some(option) {
                    return segment.opacity(0.4);
                }
                segment
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgb(if active { crate::theme::current().accent } else { crate::theme::current().surface }))
                            .text_color(rgb(if active { crate::theme::current().accent_text } else { crate::theme::current().text }))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings
                            .update(cx, |settings, cx| on_pick(settings, option, cx));
                    }))
            }))
    }

    /// The DND section: the manual toggle as its own card like the
    /// page's other toggles, with the quiet-hours schedule revealed
    /// beneath it (the schedule toggle appears when DND is on, the
    /// two end fields and the urgent pass-through when the schedule
    /// is on; first switch-on seeds 22 to 7). Each end is a list of
    /// hours, shown as the clock setting asks.
    fn dnd_section(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let notifications = self.settings.read(cx).notifications;
        let dnd = notifications.dnd;
        let enabled =
            notifications.quiet_from.is_some() && notifications.quiet_to.is_some();
        let from_row = self.quiet_time_row(
            "From",
            QuietEnd::From,
            notifications.quiet_from,
            cx,
        );
        let to_row = self.quiet_time_row(
            "To",
            QuietEnd::To,
            notifications.quiet_to,
            cx,
        );
        let settings = self.settings.clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(crate::controls::toggle_row(
                "toggle-dnd",
                "icons/bell.svg",
                "Do not disturb",
                dnd,
                move |_, _, cx| {
                    settings.update(cx, |settings, cx| {
                        let dnd = !settings.notifications.dnd;
                        settings.set_notifications_dnd(dnd, cx);
                    });
                },
            ))
            .when(dnd, |el| {
                el.child({
                    let settings = self.settings.clone();
                    crate::controls::toggle_row(
                        "toggle-quiet",
                        "icons/moon.svg",
                        "Schedule quiet hours",
                        enabled,
                        move |_, _, cx| {
                            settings.update(cx, |settings, cx| {
                                let on = !(settings.notifications.quiet_from.is_some()
                                    && settings.notifications.quiet_to.is_some());
                                let (from, to) = if on {
                                    (Some(22), Some(7))
                                } else {
                                    (None, None)
                                };
                                settings.set_quiet_hours(from, to, cx);
                            });
                        },
                    )
                })
            })
            .when(dnd && enabled, |el| {
                el.child(from_row)
                    .child(to_row)
                    .child({
                        let settings = self.settings.clone();
                        crate::controls::toggle_row(
                            "toggle-quiet-urgent",
                            "icons/shield-check.svg",
                            "Let critical through",
                            notifications.quiet_urgent,
                            move |_, _, cx| {
                                settings.update(cx, |settings, cx| {
                                    let urgent = !settings.notifications.quiet_urgent;
                                    settings.set_quiet_urgent(urgent, cx);
                                });
                            },
                        )
                    })
            })
    }

    /// One quiet-hours end, picked from a list of whole hours.
    fn quiet_time_row(
        &mut self,
        name: &str,
        which: QuietEnd,
        hour: Option<u8>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let twelve_hour = self.settings.read(cx).clock.twelve_hour;
        let options: Vec<String> = (0..24)
            .map(|hour| crate::settings::format_time(hour, 0, twelve_hour))
            .collect();
        let current = usize::from(hour.unwrap_or(0)).min(23);
        let open = self.quiet_menu == Some(which);
        let picker = kit::dropdown(
            cx,
            &format!("quiet-{which:?}"),
            options[current].clone(),
            options,
            current,
            open,
            move |this: &mut Self, _, cx| {
                this.quiet_menu = (this.quiet_menu != Some(which)).then_some(which);
                cx.notify();
            },
            move |index, this: &mut Self, _, cx| {
                this.quiet_menu = None;
                this.settings.update(cx, |settings, cx| {
                    let hour = Some(index as u8);
                    let s = &settings.notifications;
                    let (from, to) = match which {
                        QuietEnd::From => (hour, s.quiet_to),
                        QuietEnd::To => (s.quiet_from, hour),
                    };
                    settings.set_quiet_hours(from, to, cx);
                });
            },
            |this: &mut Self, _, cx| {
                this.quiet_menu = None;
                cx.notify();
            },
        );
        kit::setting_row(name, picker)
    }

    fn bar_page(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let bar = self.settings.read(cx).bar.clone();
        div()
            .id("page-bar")
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .child(kit::setting_row(
                "Height",
                self.segmented(
                    "height",
                    &HEIGHTS,
                    bar.height,
                    |v| format!("{v}"),
                    move |settings, value, cx| settings.set_height(value, cx),
                    cx,
                ),
            ))
            .child(kit::setting_row(
                "Position",
                self.segmented(
                    "position",
                    &POSITIONS,
                    bar.position,
                    |v| v.label().to_string(),
                    move |settings, value, cx| settings.set_position(value, cx),
                    cx,
                ),
            ))
            .child(kit::setting_row(
                "Offset",
                self.segmented(
                    "offset",
                    &OFFSETS,
                    bar.offset_top,
                    |v| format!("{v}"),
                    move |settings, value, cx| settings.set_offset_top(value, cx),
                    cx,
                ),
            ))
            .child(kit::setting_row(
                "Width",
                self.segmented(
                    "width",
                    &WIDTHS,
                    bar.width,
                    |v| v.label().to_string(),
                    move |settings, value, cx| settings.set_width(value, cx),
                    cx,
                ),
            ))
            .when(bar.width != BarWidth::Full, |el| {
                el.child(kit::setting_row(
                    "Align",
                    self.segmented(
                        "align",
                        &ALIGNS,
                        bar.align,
                        |v| v.label().to_string(),
                        move |settings, value, cx| settings.set_align(value, cx),
                        cx,
                    ),
                ))
            })
            .child(kit::setting_row(
                "Corner radius",
                self.segmented(
                    "radius",
                    &RADII,
                    bar.radius,
                    |v| v.label().to_string(),
                    move |settings, value, cx| settings.set_radius(value, cx),
                    cx,
                ),
            ))
            .child(kit::setting_row("Rounded corners", self.corner_toggles(cx)))
            .child(crate::controls::toggle_row(
                "toggle-attach-panels",
                "icons/link.svg",
                "Attach panels to bar and dock",
                bar.attach_panels,
                cx.listener(|this, _, _, cx| {
                    this.settings
                        .update(cx, |settings, cx| settings.toggle_attach_panels(cx));
                }),
            ))
            .child(crate::controls::toggle_row(
                "toggle-quick-settings",
                "icons/sliders.svg",
                "Quick settings button",
                bar.quick_settings,
                cx.listener(|this, _, _, cx| {
                    this.settings
                        .update(cx, |settings, cx| settings.toggle_quick_settings(cx));
                }),
            ))
            .child(div().px_3p5().child(kit::card_note(
                "The Status widget replaces this button while it is on the bar. Without either, open quick settings with the command: kuma-shell msg quick-settings",
            )))
    }

    fn corner_toggles(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let bar = self.settings.read(cx).bar.clone();
        let corners = [
            ("TL", Corner::TopLeft, bar.corners.top_left),
            ("TR", Corner::TopRight, bar.corners.top_right),
            ("BL", Corner::BottomLeft, bar.corners.bottom_left),
            ("BR", Corner::BottomRight, bar.corners.bottom_right),
        ];
        // the segmented control's idiom: an inset tray, the active
        // answer fills the accent
        div()
            .id("corner-toggles")
            .flex()
            .gap_0p5()
            .p_0p5()
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(crate::theme::current().inset))
            .children(corners.iter().map(|&(label, corner, active)| {
                div()
                    .id(SharedString::from(format!(
                        "corner-{}",
                        format!("{corner:?}")
                    )))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_size(px(design::TEXT_SMALL))
                    .cursor_pointer()
                    .bg(rgb(if active { crate::theme::current().accent } else { crate::theme::current().inset }))
                    .text_color(rgb(if active { crate::theme::current().accent_text } else { crate::theme::current().text_dim }))
                    .hover(|style| {
                        style
                            .bg(rgb(if active { crate::theme::current().accent } else { crate::theme::current().surface }))
                            .text_color(rgb(if active { crate::theme::current().accent_text } else { crate::theme::current().text }))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings
                            .update(cx, |settings, cx| settings.toggle_corner(corner, cx));
                    }))
                    .child(label.to_string())
            }))
    }

    /// Read the installed apps, for the Dock page's pins.
    fn scan_dock_apps(&mut self, cx: &mut Context<Self>) {
        let dock = self.settings.read(cx).dock.clone();
        // a newer scan drops this one
        self.dock_scan = Some(cx.spawn(async move |this, cx| {
            let (apps, icons) = cx
                .background_spawn(async move {
                    let apps = crate::launcher::load_apps_by_id();
                    let pins = dock.shown_pins(&apps);
                    let wanted = apps
                        .iter()
                        .filter(|app| crate::settings::pin_index(&pins, &app.id).is_some())
                        .map(|app| (app.id.to_lowercase(), app.icon.clone()))
                        .collect();
                    let pixels = crate::dock::icon_pixels(crate::settings::DockSize::Medium);
                    (apps, crate::dock::decode_icons(wanted, pixels))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.dock_apps = Some(apps);
                this.dock_icons = icons.into_iter().collect();
                cx.notify();
            });
        }));
    }

    /// The pins in order: drag one to move it, or remove it.
    fn pinned_apps(&mut self, cx: &mut Context<Self>) -> Option<gpui::Stateful<Div>> {
        if self.dock_scan.is_none() {
            let changes = crate::app_watch::changes(cx);
            cx.observe(&changes, |this, _, cx| this.scan_dock_apps(cx)).detach();
            self.scan_dock_apps(cx);
        }
        // before the scan, every app would look missing
        let apps = self.dock_apps.as_ref()?;
        let shown = self.settings.read(cx).dock.shown_pins(apps);
        let theme = crate::theme::current();
        let preview = self.pin_preview.filter(|_| cx.has_active_drag());
        let count = shown.len();
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        for (index, id) in shown.iter().enumerate() {
            let app = apps.iter().find(|app| app.id.eq_ignore_ascii_case(id));
            let label = app.map_or(id, |app| &app.name).clone();
            let icon = self.dock_icons.get(&id.to_lowercase()).cloned().flatten();
            if preview == Some(index) {
                rows.push(self.drop_line().into_any_element());
            }
            let icon = match icon {
                Some(crate::imaging::IconImage::Raster(raster)) => {
                    img(gpui::ImageSource::Render(raster)).size(px(24.)).into_any_element()
                }
                Some(crate::imaging::IconImage::Svg(bytes)) => {
                    gpui::svg().data(&bytes).size(px(24.)).into_any_element()
                }
                None => gpui::svg()
                    .path("icons/dock.svg")
                    .size(px(24.))
                    .text_color(rgb(theme.text_dim))
                    .into_any_element(),
            };
            let remove = {
                let (id, shown) = (id.clone(), shown.clone());
                cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.settings.update(cx, |settings, cx| settings.dock_unpin(&id, &shown, cx));
                })
            };
            rows.push(
                div()
                    .id(SharedString::from(format!("pin-{id}")))
                    .flex()
                    .items_center()
                    .gap_3()
                    .h(px(44.))
                    .pl_3()
                    .pr_2()
                    .rounded(px(design::RADIUS_CONTROL))
                    .bg(rgb(theme.inset))
                    .cursor_grab()
                    .child(
                        gpui::svg()
                            .path("icons/grip.svg")
                            .flex_none()
                            .size(px(16.))
                            .text_color(rgb(theme.text_dim)),
                    )
                    .child(
                        div().flex_none().when(app.is_none(), |el| el.opacity(0.35)).child(icon),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(design::TEXT_BODY))
                            .text_color(rgb(theme.text))
                            .child(label.clone()),
                    )
                    .when(app.is_none(), |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(px(design::TEXT_SMALL))
                                .text_color(rgb(theme.text_dim))
                                .child("Not installed"),
                        )
                    })
                    .child(
                        kit::icon_button(
                            format!("unpin-{id}"),
                            "icons/x.svg",
                            kit::ButtonVariant::Ghost,
                            remove,
                        )
                        .flex_none()
                        .tooltip(kit::text_tooltip("Remove from dock".into())),
                    )
                    .on_drag(PinDrag { id: id.clone(), label }, |drag, _, _, cx| {
                        cx.new(|_| WidgetDragGhost { label: drag.label.clone() })
                    })
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<PinDrag>, _, cx| {
                            let at = event.event.position;
                            if event.bounds.contains(&at) {
                                let after = at.y > event.bounds.center().y;
                                this.pin_preview = Some(index + usize::from(after));
                                cx.notify();
                            }
                        },
                    ))
                    .into_any_element(),
            );
        }
        if preview == Some(count) {
            rows.push(self.drop_line().into_any_element());
        }
        let note = if count == 0 {
            "No pinned apps. Right-click an app in the dock or launcher to pin it."
        } else {
            "Drag to reorder. Right-click an app in the dock or launcher to pin it."
        };
        Some(
            kit::card("pinned-apps")
                .flex()
                .flex_col()
                .gap_2()
                .child(kit::card_title("Pinned apps"))
                .children(rows)
                .child(kit::card_note(note))
                // between rows, the last gap stands. Off the list, none does
                .on_drag_move(cx.listener(|this, event: &DragMoveEvent<PinDrag>, _, cx| {
                    if !event.bounds.contains(&event.event.position) {
                        this.pin_preview = None;
                        cx.notify();
                    }
                }))
                .on_drop(cx.listener(move |this, drag: &PinDrag, _, cx| {
                    if let Some(place) = this.pin_preview.take() {
                        this.settings.update(cx, |settings, cx| {
                            settings.dock_place(&drag.id, place, &shown, cx);
                        });
                    }
                })),
        )
    }

    /// The chosen screens, and any others that are connected.
    fn dock_screens(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let Some(chosen) = self.settings.read(cx).dock.screens.clone() else {
            return Vec::new();
        };
        let connected = connected_screens(cx);
        let mut names = connected.clone();
        names.extend(chosen.iter().filter(|name| !connected.contains(name)).cloned());
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        for name in names {
            let label = if connected.contains(&name) {
                name.clone()
            } else {
                format!("{name} (not connected)")
            };
            let (settings, connected) = (self.settings.clone(), connected.clone());
            let on = chosen.contains(&name);
            rows.push(
                crate::controls::toggle_row(
                    &format!("dock-screen-{name}"),
                    "icons/monitor.svg",
                    &label,
                    on,
                    move |_, _, cx| {
                        settings.update(cx, |settings, cx| {
                            settings.toggle_dock_screen(&name, &connected, cx);
                        });
                    },
                )
                .into_any_element(),
            );
        }
        let note = if chosen.iter().any(|name| connected.contains(name)) {
            "The dock stays on at least one connected screen."
        } else {
            "None of the chosen screens is connected, so the dock is on all of them."
        };
        rows.push(kit::card_note(note).into_any_element());
        rows
    }

    /// The dock page: whether, where and when it shows, what is on it,
    /// and its pins.
    fn dock_page(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let pinned_apps = self.pinned_apps(cx);
        let screens = self.dock_screens(cx);
        let settings = self.settings.read(cx);
        let auto_hide = settings.dock.auto_hide;
        let this_workspace = settings.dock.this_workspace;
        let launcher = settings.dock.launcher;
        let choose = settings.dock.screens.is_some();
        let enabled = settings.dock.enabled;
        let position = settings.dock.position;
        let size = settings.dock.size;
        let bar = settings.bar.position;

        let positions = [
            crate::settings::DockPosition::Bottom,
            crate::settings::DockPosition::Top,
            crate::settings::DockPosition::Left,
            crate::settings::DockPosition::Right,
        ];
        let position_segmented = self.segmented_except(
            "dock-position",
            &positions,
            position,
            positions.into_iter().find(|position| position.is_bars(bar)),
            |position| position.label().to_string(),
            |settings, position: crate::settings::DockPosition, cx| {
                settings.set_dock_position(position, cx);
            },
            cx,
        );
        let size_segmented = self.segmented(
            "dock-size",
            &[
                crate::settings::DockSize::Small,
                crate::settings::DockSize::Medium,
                crate::settings::DockSize::Large,
            ],
            size,
            |size| size.label().to_string(),
            |settings, size: crate::settings::DockSize, cx| settings.set_dock_size(size, cx),
            cx,
        );
        let show_segmented = self.segmented(
            "dock-show",
            &[false, true],
            auto_hide,
            |hide| if hide { "auto-hide" } else { "always" }.to_string(),
            |settings, hide, cx| settings.set_dock_auto_hide(hide, cx),
            cx,
        );
        let windows_segmented = self.segmented(
            "dock-windows",
            &[false, true],
            this_workspace,
            |this| if this { "this workspace" } else { "every workspace" }.to_string(),
            |settings, this, cx| settings.set_dock_this_workspace(this, cx),
            cx,
        );
        let screens_segmented = self.segmented(
            "dock-screens",
            &[false, true],
            choose,
            |choose| if choose { "choose" } else { "all" }.to_string(),
            |settings, choose, cx| {
                if choose != settings.dock.screens.is_some() {
                    settings.set_dock_screens(choose.then(|| connected_screens(cx)), cx);
                }
            },
            cx,
        );
        let launcher_handle = self.settings.clone();

        let settings_handle = self.settings.clone();
        div()
            .id("page-dock")
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .child(crate::controls::toggle_row(
                "dock-enabled",
                "icons/dock.svg",
                "Show the app dock",
                enabled,
                move |_, _, cx| {
                    settings_handle.update(cx, |settings, cx| {
                        let enabled = !settings.dock.enabled;
                        settings.set_dock_enabled(enabled, cx);
                    });
                },
            ))
            .child(kit::setting_row("Position", position_segmented))
            .child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text_dim))
                    .child(format!("The {} edge is used by the bar.", bar.label())),
            )
            .child(kit::setting_row("Size", size_segmented))
            .child(kit::setting_row("When to show it", show_segmented))
            .when(auto_hide, |el| {
                el.child(kit::card_note("Move the pointer to the dock's edge to show it."))
            })
            .child(kit::setting_row("Windows from", windows_segmented))
            .child(kit::setting_row("Screens", screens_segmented))
            .children(screens)
            .child(crate::controls::toggle_row(
                "dock-launcher",
                "icons/apps.svg",
                "Launcher button",
                launcher,
                move |_, _, cx| {
                    launcher_handle.update(cx, |settings, cx| {
                        let launcher = !settings.dock.launcher;
                        settings.set_dock_launcher(launcher, cx);
                    });
                },
            ))
            .children(pinned_apps)
    }

    /// The idle page: the three clauses of the idle contract, in
    /// execution order. Each clock wears an on/off toggle and a
    /// click-to-edit minute field; Enter or a click anywhere else
    /// commits the whole number, nothing is written per keystroke.
    /// The clocks are independent, never clamped, and a dim note says
    /// when the order would surprise.
    /// The night light page: the toggle, the temperature, and the
    /// optional window ("HH:MM" each). The window rules are pinned in
    /// settings.rs tests: start == end is the whole day, start > end
    /// spans midnight.
    /// The night light page: the toggle, the temperature, and the
    /// optional window as dropdowns (hour, minute, and AM/PM on a
    /// 12-hour clock). The
    /// window rules are pinned in settings.rs tests: start == end is
    /// the whole day, start > end spans midnight.
    fn night_light_page(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        const TEMPS: [u32; 6] = [6500, 5000, 4000, 3400, 2700, 2500];
        let config = self.settings.read(cx).night_light.clone();
        let twelve_hour = self.settings.read(cx).clock.twelve_hour;
        let settings_handle = self.settings.clone();

        /// One dropdown of the trio, wired to the view's menu state
        /// and the settings mutator.
        fn time_dropdown(
            this: &mut SettingsView,
            which: NightField,
            part: NightPart,
            value: Option<&str>,
            cx: &mut Context<SettingsView>,
        ) -> gpui::Stateful<Div> {
            let twelve_hour = this.settings.read(cx).clock.twelve_hour;
            let (hour, minute, meridiem) = crate::settings::to_12h(value);
            let (options, current): (Vec<String>, usize) = match part {
                NightPart::Hour if !twelve_hour => (
                    (0..24).map(|hour| format!("{hour:02}")).collect(),
                    hour + 12 * meridiem,
                ),
                NightPart::Hour => (
                    crate::settings::HOUR_CHOICES
                        .iter()
                        .map(|h| h.to_string())
                        .collect(),
                    hour,
                ),
                NightPart::Minute => (
                    crate::settings::MINUTE_CHOICES
                        .iter()
                        .map(|m| m.to_string())
                        .collect(),
                    minute,
                ),
                NightPart::Meridiem => (
                    crate::settings::MERIDIEM_CHOICES
                        .iter()
                        .map(|m| m.to_string())
                        .collect(),
                    meridiem,
                ),
            };
            let label = options[current].clone();
            let id = format!("night-{which:?}-{part:?}");
            let open = this.night_menu == Some((which, part));
            kit::dropdown(
                cx,
                &id,
                label,
                options,
                current,
                open,
                // toggle
                move |this: &mut SettingsView, _, cx| {
                    this.night_menu =
                        if this.night_menu == Some((which, part)) {
                            None
                        } else {
                            Some((which, part))
                        };
                    cx.notify();
                },
                // pick: recompute this half's "HH:MM", keep the other
                move |index, this: &mut SettingsView, _, cx| {
                    this.night_menu = None;
                    this.settings.update(cx, |settings, cx| {
                        let s = &settings.night_light;
                        let (hour, minute, meridiem) = crate::settings::to_12h(
                            match which {
                                NightField::Start => s.window_start.as_deref(),
                                NightField::End => s.window_end.as_deref(),
                            },
                        );
                        let (hour, minute, meridiem) = match part {
                            NightPart::Hour if !twelve_hour => {
                                (index % 12, minute, index / 12)
                            }
                            NightPart::Hour => (index, minute, meridiem),
                            NightPart::Minute => (hour, index, meridiem),
                            NightPart::Meridiem => (hour, minute, index),
                        };
                        let value = crate::settings::from_12h(hour, minute, meridiem);
                        let (start, end) = match which {
                            NightField::Start => (Some(value), s.window_end.clone()),
                            NightField::End => (s.window_start.clone(), Some(value)),
                        };
                        settings.set_night_light_window(start, end, cx);
                    });
                },
                // close
                move |this: &mut SettingsView, _, cx| {
                    this.night_menu = None;
                    cx.notify();
                },
            )
        }

        let start = config.window_start.clone();
        let end = config.window_end.clone();
        let scheduled = start.is_some() && end.is_some();
        let start_row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(crate::theme::current().text))
                    .child("From"),
            )
            .child(time_dropdown(
                self, NightField::Start, NightPart::Hour, start.as_deref(), cx,
            ))
            .child(time_dropdown(
                self, NightField::Start, NightPart::Minute, start.as_deref(), cx,
            ))
            .children(twelve_hour.then(|| {
                time_dropdown(
                    self, NightField::Start, NightPart::Meridiem, start.as_deref(), cx,
                )
            }));
        let end_row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(crate::theme::current().text))
                    .child("To"),
            )
            .child(time_dropdown(
                self, NightField::End, NightPart::Hour, end.as_deref(), cx,
            ))
            .child(time_dropdown(
                self, NightField::End, NightPart::Minute, end.as_deref(), cx,
            ))
            .children(twelve_hour.then(|| {
                time_dropdown(
                    self, NightField::End, NightPart::Meridiem, end.as_deref(), cx,
                )
            }));

        // The window card: one honest switch over the two states the
        // backend always had, with the dropdowns dimmed but visible
        // outside Scheduled (showing what Scheduled would start
        // from) instead of the old implicit rule where a state the
        // UI could not show did the work.
        let shown_window = if scheduled {
            (start.clone().unwrap_or_default(), end.clone().unwrap_or_default())
        } else {
            self.night_last_window
                .clone()
                .unwrap_or_else(|| {
                    (
                        crate::settings::NIGHT_DEFAULT_WINDOW.0.into(),
                        crate::settings::NIGHT_DEFAULT_WINDOW.1.into(),
                    )
                })
        };
        let dim_time_chip = |value: &str| {
            let text = crate::settings::parse_hhmm(value)
                .map(|(hour, minute)| {
                    crate::settings::format_time(hour, minute, twelve_hour)
                })
                .unwrap_or_default();
            div()
                .text_size(px(design::TEXT_BODY))
                .text_color(rgb(crate::theme::current().text_dim))
                .child(text)
        };
        let window_card = if scheduled {
            kit::card("night-light-window")
                .child(kit::card_note(&format!(
                    "Scheduled: only tint between these times. {} to {} spans midnight.",
                    crate::settings::format_time(21, 0, twelve_hour),
                    crate::settings::format_time(7, 0, twelve_hour),
                )))
                .child(start_row)
                .child(end_row)
        } else {
            kit::card("night-light-window")
                .child(kit::card_note(
                    "Always: tint whenever night light is on, day and night.",
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .opacity(0.55)
                        .child(
                            div()
                                .text_size(px(design::TEXT_BODY))
                                .text_color(rgb(crate::theme::current().text_dim))
                                .child("From"),
                        )
                        .child(dim_time_chip(&shown_window.0)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .opacity(0.55)
                        .child(
                            div()
                                .text_size(px(design::TEXT_BODY))
                                .text_color(rgb(crate::theme::current().text_dim))
                                .child("To"),
                        )
                        .child(dim_time_chip(&shown_window.1)),
                )
        };

        div()
            .id("page-night-light")
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .child(crate::controls::toggle_row(
                "night-light-toggle",
                "icons/moon.svg",
                "Night light",
                config.enabled,
                move |_, _, cx| {
                    settings_handle.update(cx, |settings, cx| {
                        settings.set_night_light_enabled(!settings.night_light.enabled, cx)
                    });
                },
            ))
            .child(kit::setting_row(
                "Temperature",
                self.segmented(
                    "night-kelvin",
                    &TEMPS,
                    config.kelvin,
                    |kelvin| format!("{kelvin}K"),
                    |settings, kelvin, cx| settings.set_night_light_kelvin(kelvin, cx),
                    cx,
                ),
            ))
            .child(
                kit::setting_row(
                    "Schedule",
                    self.night_schedule_segmented(scheduled, cx),
                ),
            )
            .child(window_card)
    }

    /// The window card's Always/Scheduled switch, a hand-rolled pair
    /// of the settings segmented's segments: the generic helper's
    /// mutator sees only `Settings`, and the flip has to move the
    /// window through the view's memory (leaving Scheduled stashes
    /// it; returning to Scheduled restores it before the config
    /// defaults get a say).
    fn night_schedule_segmented(
        &mut self,
        scheduled: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id("seg-night-schedule")
            .flex()
            .gap_0p5()
            .p_0p5()
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(crate::theme::current().inset))
            .children([false, true].iter().map(|&option| {
                let active = option == scheduled;
                div()
                    .id(SharedString::from(format!("seg-night-schedule-{option}")))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_size(px(design::TEXT_SMALL))
                    .cursor_pointer()
                    .bg(rgb(if active { crate::theme::current().accent } else { crate::theme::current().inset }))
                    .text_color(rgb(if active { crate::theme::current().accent_text } else { crate::theme::current().text_dim }))
                    .hover(|style| {
                        style
                            .bg(rgb(if active { crate::theme::current().accent } else { crate::theme::current().surface }))
                    })
                    .tooltip(kit::text_tooltip(
                        if option { "Scheduled" } else { "Always" }.into(),
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !option {
                            // leaving Scheduled behind: remember its
                            // window in memory, not in the config
                            let night = &this.settings.read(cx).night_light;
                            if let (Some(start), Some(end)) =
                                (&night.window_start, &night.window_end)
                            {
                                this.night_last_window = Some((start.clone(), end.clone()));
                            }
                        }
                        this.settings.update(cx, |settings, cx| {
                            settings.set_night_light_scheduled(option, cx)
                        });
                        cx.notify();
                    }))
                    .child(if option { "Scheduled" } else { "Always" })
            }))
    }

    /// The result of a displays probe, from the 2s tick or a one-shot
    /// kick: the outputs are the page's truth, the error is why there
    /// was no truth this time.
    fn take_probe(
        &mut self,
        result: anyhow::Result<Vec<crate::displays::Output>>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(outputs) => {
                self.displays = outputs;
                self.displays_error = None;
            }
            Err(err) => self.displays_error = Some(format!("{err:#}")),
        }
        self.displays_probed = true;
        cx.notify();
    }

    /// One displays probe right now, off the UI thread. The page
    /// switch and every apply kick this; the 2s tick is the net.
    fn probe_soon(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { crate::displays::probe() }).await;
            let _ = this.update(cx, |this, cx| this.take_probe(result, cx));
        })
        .detach();
    }

    /// Apply one display setting live, then persist the delta. The
    /// live apply is what the eyes see; the store write is what a
    /// reboot reads. Parse failures pause persistence only: the file
    /// is never rewritten over content the shell cannot parse. A
    /// failed apply persists nothing: the store records only pins
    /// niri accepted or reported missing.
    fn apply_display_pin(
        &mut self,
        output: String,
        pin: crate::displays::Pin,
        cx: &mut Context<Self>,
    ) {
        self.displays_note = None;
        match crate::displays::apply(&output, &pin) {
            // the live apply failed: nothing changed, so the store
            // keeps its old pins; persisting here would queue a
            // change the user never saw
            Err(err) => {
                self.displays_error =
                    Some(format!("the change did not apply: {err:#}"));
            }
            Ok(applied) => {
                match applied {
                    crate::displays::Applied::OutputMissing => {
                        self.displays_note = Some(format!(
                            "{output} is not connected right now; the setting will apply when it is plugged in"
                        ));
                    }
                    crate::displays::Applied::Yes => {}
                }
                match crate::displays::persist(&output, &pin) {
                    Ok(()) => self.store_error = None,
                    Err(err) => self.store_error = Some(format!("{err:#}")),
                }
            }
        }
        self.probe_soon(cx);
        cx.notify();
    }

    /// Forget one output's stored delta: niri's include watch reloads,
    /// the reload drops the temporary overrides, defaults flow again.
    fn reset_display(&mut self, output: String, cx: &mut Context<Self>) {
        match crate::displays::reset(&output) {
            Ok(()) => self.store_error = None,
            Err(err) => self.store_error = Some(format!("{err:#}")),
        }
        self.displays_arm = None;
        self.probe_soon(cx);
        cx.notify();
    }

    /// The displays page: one card per output with enable, mode,
    /// scale, rotation, arrangement, and VRR, plus a reset per card.
    /// Niri's IPC is the whole mechanism (ADR-0014); under another
    /// compositor the page says so and does nothing.
    fn displays_page(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        if !crate::displays::available() {
            return div()
                .id("page-displays")
                .flex_1()
                .child(kit::empty_state(
                    "icons/monitor.svg",
                    "Displays",
                    "Output settings ride the niri IPC socket, which this session does not have.",
                ));
        }
        let outputs = self.displays.clone();
        let mut page = div()
            .id("page-displays")
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll();
        if let Some(err) = &self.displays_error {
            page = page.child(error_line(err));
        }
        if let Some(err) = &self.store_error {
            page = page.child(error_line(&format!(
                "Changes still apply live, but the saved copy failed: {err}"
            )));
        }
        if let Some(note) = &self.displays_note {
            page = page.child(error_line(note));
        }
        if outputs.is_empty() && self.displays_error.is_none() {
            if self.displays_probed {
                page = page.child(kit::empty_state(
                    "icons/monitor.svg",
                    "No displays",
                    "Nothing is connected right now.",
                ));
            } else {
                page = page.child(kit::card_note("Reading outputs..."));
            }
        }
        page.children(outputs.iter().map(|output| {
            self.display_card(output, cx)
        }))
    }

    /// One output's card: title and state line, then a row per
    /// setting. A switched-off output shows only enable and reset,
    /// because niri reports no geometry for it.
    fn display_card(
        &mut self,
        output: &crate::displays::Output,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let mut title = output.name.clone();
        for part in [output.make.as_str(), output.model.as_str()] {
            if !part.is_empty() && part != "Unknown" {
                title.push(' ');
                title.push_str(part);
            }
        }
        let card = kit::card(format!("display-{}", output.name))
            .child(kit::card_title(&title))
            .child(kit::card_note(&output.state_line()));
        if !output.enabled {
            return card
                .child(self.display_enable_row(output, cx))
                .child(self.display_reset_row(&output.name, cx));
        }
        // The last enabled display gets no enable row: turning it off
        // blanks the session, and the page that would undo it lives on
        // the display just switched off. A display that is off always
        // keeps its row, since turning it on is always safe.
        let card = if crate::displays::would_leave_no_display(&self.displays, &output.name) {
            card
        } else {
            card.child(self.display_enable_row(output, cx))
        };
        card.child(self.display_mode_row(output, cx))
            .child(self.display_scale_row(output, cx))
            .child(self.display_transform_row(output, cx))
            .child(self.display_position_row(output, cx))
            .child(self.display_vrr_section(output, cx))
            .child(self.display_reset_row(&output.name, cx))
    }

    /// The one dropdown helper for the page: open state in
    /// `displays_menu` keyed by control id, pick closes and applies.
    fn display_dropdown(
        &mut self,
        id: String,
        label: String,
        options: Vec<String>,
        current: usize,
        on_pick: impl Fn(usize, &mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let open = self.displays_menu.as_deref() == Some(id.as_str());
        let id_for_toggle = id.clone();
        kit::dropdown(
            cx,
            &id,
            label,
            options,
            current,
            open,
            move |this: &mut SettingsView, _, cx| {
                this.displays_menu =
                    if this.displays_menu.as_deref() == Some(id_for_toggle.as_str()) {
                        None
                    } else {
                        Some(id_for_toggle.clone())
                    };
                cx.notify();
            },
            move |index: usize, this: &mut SettingsView, window, cx| {
                this.displays_menu = None;
                on_pick(index, this, window, cx);
            },
            move |this: &mut SettingsView, _, cx| {
                this.displays_menu = None;
                cx.notify();
            },
        )
    }

    fn display_enable_row(
        &self,
        output: &crate::displays::Output,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let name = output.name.clone();
        let enabled = output.enabled;
        kit::setting_row("Enabled", crate::controls::toggle_switch(enabled))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                // backstop for a stale render: the card hides this row
                // when switching the output off would blank the session,
                // but the probe can move between render and click; the
                // note clears on the next apply
                if enabled
                    && crate::displays::would_leave_no_display(&this.displays, &name)
                {
                    this.displays_note = Some(format!(
                        "cannot turn off {name}: it is the only display that is on"
                    ));
                    cx.notify();
                    return;
                }
                this.apply_display_pin(name.clone(), crate::displays::Pin::Off(enabled), cx);
            }))
    }

    fn display_mode_row(
        &mut self,
        output: &crate::displays::Output,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let name = output.name.clone();
        let modes = output.modes.clone();
        let mut options = vec!["Auto".to_string()];
        for mode in &modes {
            options.push(format!(
                "{}x{} @ {} Hz",
                mode.width,
                mode.height,
                crate::displays::fmt_f64(mode.refresh_mhz as f64 / 1000.)
            ));
        }
        // the observed mode is the truth; Auto reads as current only
        // when niri has no mode to name, which an enabled output
        // always does
        let current = output
            .current_mode
            .map(|index| index + 1)
            .unwrap_or(0)
            .min(options.len() - 1);
        kit::setting_row(
            "Mode",
            self.display_dropdown(
                format!("display-{}-mode", name),
                options[current].clone(),
                options,
                current,
                move |index, this, _, cx| {
                    let pin = match index.checked_sub(1).and_then(|index| modes.get(index)) {
                        Some(mode) => crate::displays::Pin::Mode(Some(
                            crate::displays::ModeSpec {
                                width: mode.width,
                                height: mode.height,
                                refresh_mhz: Some(mode.refresh_mhz),
                            },
                        )),
                        None => crate::displays::Pin::Mode(None),
                    };
                    this.apply_display_pin(name.clone(), pin, cx);
                },
                cx,
            ),
        )
    }

    fn display_scale_row(
        &mut self,
        output: &crate::displays::Output,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        const SCALES: [f64; 7] = [1., 1.25, 1.5, 1.75, 2., 2.5, 3.];
        let name = output.name.clone();
        let mut values = vec![None];
        for scale in SCALES {
            values.push(Some(scale));
        }
        // a monitor running an odd scale shows its truth in the list
        let known = values
            .iter()
            .any(|value| value.map_or(false, |value| (value - output.scale).abs() < 0.001));
        if !known {
            values.push(Some(output.scale));
            values[1..].sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        }
        let options: Vec<String> = values
            .iter()
            .map(|value| match value {
                None => "Auto".to_string(),
                Some(scale) => format!("{}%", crate::displays::fmt_f64(scale * 100.)),
            })
            .collect();
        let current = values
            .iter()
            .position(|value| value.map_or(false, |value| (value - output.scale).abs() < 0.001))
            .unwrap_or(0);
        kit::setting_row(
            "Scale",
            self.display_dropdown(
                format!("display-{}-scale", name),
                options[current].clone(),
                options,
                current,
                move |index, this, _, cx| {
                    this.apply_display_pin(
                        name.clone(),
                        crate::displays::Pin::Scale(values[index]),
                        cx,
                    );
                },
                cx,
            ),
        )
    }

    fn display_transform_row(
        &mut self,
        output: &crate::displays::Output,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let name = output.name.clone();
        let transforms = crate::displays::Transform::ALL;
        let options: Vec<String> = transforms
            .iter()
            .map(|t| transform_label(*t).to_string())
            .collect();
        let current = transforms
            .iter()
            .position(|t| *t == output.transform)
            .unwrap_or(0);
        kit::setting_row(
            "Rotation",
            self.display_dropdown(
                format!("display-{}-transform", name),
                options[current].clone(),
                options,
                current,
                move |index, this, _, cx| {
                    this.apply_display_pin(
                        name.clone(),
                        crate::displays::Pin::Transform(transforms[index]),
                        cx,
                    );
                },
                cx,
            ),
        )
    }

    /// The arrangement dropdown: auto, or flush against one edge of
    /// another enabled output. The current reading derives from the
    /// observed layout, so nudged positions read as Auto.
    fn display_position_row(
        &mut self,
        output: &crate::displays::Output,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        use crate::displays::Side;
        let name = output.name.clone();
        let mine = (output.logical_width, output.logical_height);
        let mut options = vec!["Auto".to_string()];
        let mut placements: Vec<(String, Side)> = Vec::new();
        for other in self.displays.iter().filter(|other| other.enabled) {
            if other.name == name {
                continue;
            }
            for (side, words) in [
                (Side::Left, "Left of"),
                (Side::Right, "Right of"),
                (Side::Above, "Above"),
                (Side::Below, "Below"),
            ] {
                options.push(format!("{} {}", words, other.name));
                placements.push((other.name.clone(), side));
            }
        }
        let current = placements
            .iter()
            .position(|(anchor_name, side)| {
                let Some(other) = self
                    .displays
                    .iter()
                    .find(|candidate| candidate.name == *anchor_name)
                else {
                    return false;
                };
                match side {
                    Side::Left => {
                        other.x + other.logical_width as i32 == output.x && other.y == output.y
                    }
                    Side::Right => {
                        output.x + output.logical_width as i32 == other.x && other.y == output.y
                    }
                    Side::Above => {
                        other.y + other.logical_height as i32 == output.y && other.x == output.x
                    }
                    Side::Below => {
                        output.y + output.logical_height as i32 == other.y && other.x == output.x
                    }
                }
            })
            .map(|index| index + 1)
            .unwrap_or(0)
            .min(options.len() - 1);
        kit::setting_row(
            "Arrange",
            self.display_dropdown(
                format!("display-{}-position", name),
                options[current].clone(),
                options,
                current,
                move |index, this, _, cx| {
                    let pin = match index.checked_sub(1).and_then(|index| placements.get(index)) {
                        Some((anchor_name, side)) => {
                            let Some(anchor) = this
                                .displays
                                .iter()
                                .find(|candidate| candidate.name == *anchor_name)
                            else {
                                return;
                            };
                            crate::displays::Pin::Position(Some(crate::displays::arrange(
                                anchor, *side, mine,
                            )))
                        }
                        None => crate::displays::Pin::Position(None),
                    };
                    this.apply_display_pin(name.clone(), pin, cx);
                },
                cx,
            ),
        )
    }

    fn display_vrr_section(
        &self,
        output: &crate::displays::Output,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if !output.vrr_supported {
            return div()
                .child(kit::card_note(
                    "Variable refresh rate is not supported on this monitor.",
                ))
                .into_any_element();
        }
        let name = output.name.clone();
        let pin_now = if output.vrr_enabled {
            crate::displays::Pin::Vrr(None)
        } else {
            crate::displays::Pin::Vrr(Some(false))
        };
        kit::setting_row(
            "Variable refresh rate",
            crate::controls::toggle_switch(output.vrr_enabled),
        )
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.apply_display_pin(name.clone(), pin_now.clone(), cx);
        }))
        .into_any_element()
    }

    /// Reset: delete the output's stored block and let niri's reload
    /// forget the temporary overrides. Two clicks, then gone.
    fn display_reset_row(&self, name: &str, cx: &mut Context<Self>) -> Div {
        let armed = self.displays_arm.as_deref() == Some(name);
        let name_owned = name.to_string();
        let row = div().flex().justify_end().gap_2();
        if armed {
            row.child(kit::button(
                format!("reset-keep-{name}"),
                "Keep",
                None,
                kit::ButtonVariant::Ghost,
                cx.listener(|this, _, _, cx| {
                    this.displays_arm = None;
                    cx.notify();
                }),
            ))
            .child(kit::button(
                format!("reset-confirm-{name}"),
                "Really reset?",
                None,
                kit::ButtonVariant::Destructive,
                cx.listener(move |this, _, _, cx| {
                    this.reset_display(name_owned.clone(), cx);
                }),
            ))
        } else {
            row.child(kit::button(
                format!("reset-arm-{name}"),
                "Reset",
                None,
                kit::ButtonVariant::Ghost,
                cx.listener(move |this, _, _, cx| {
                    this.displays_arm = Some(name_owned.clone());
                    cx.notify();
                }),
            ))
        }
    }

    fn idle_page(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let idle = self.settings.read(cx).idle;
        let lock_row = self.idle_number_row(
            "idle-lock",
            "icons/lock.svg",
            "Lock after",
            EditField::Lock,
            idle.lock_timeout,
            900,
            cx,
        );
        let screen_row = self.idle_number_row(
            "idle-screen-off",
            "icons/brightness.svg",
            "Screens off after",
            EditField::ScreenOff,
            idle.screen_off_timeout,
            960,
            cx,
        );

        let settings_handle = self.settings.clone();
        div()
            .id("page-idle")
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            // a press anywhere commits the open field: click-away is
            // apply, not discard
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| this.commit_num_edit(cx)),
            )
            .child(
                kit::card("idle-timeouts")
                    .child(lock_row)
                    .child(screen_row)
                    .when(self.num_edit.is_some(), |el| {
                        el.child(
                            div()
                                .text_size(px(design::TEXT_SMALL))
                                .text_color(rgb(crate::theme::current().text_dim))
                                .child("Enter or click away to apply."),
                        )
                    }),
            )
            .child(crate::controls::toggle_row(
                "idle-lock-before-suspend",
                "icons/shield.svg",
                "Lock before sleep",
                idle.lock_before_suspend,
                move |_, _, cx| {
                    settings_handle.update(cx, |settings, cx| {
                        let enabled = !settings.idle.lock_before_suspend;
                        settings.set_idle_lock_before_suspend(enabled, cx);
                    });
                },
            ))
            .when(
                idle.lock_timeout > 0 && idle.screen_off_timeout > 0,
                |el| {
                    el.when(idle.screen_off_timeout < idle.lock_timeout, |el| {
                        el.child(
                            div()
                                .text_size(px(design::TEXT_SMALL))
                                .text_color(rgb(crate::theme::current().text_dim))
                                .child(
                                    "Screens blank before the lock engages. The clocks are independent, nothing is clamped.",
                                ),
                        )
                    })
                },
            )
    }

    /// The about page: what is running and where it lives. Static on
    /// purpose: nothing here reads state, so it renders the same on
    /// any day.
    fn about_page(&mut self, _cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        kit::card("about")
            // the name rides larger than the version under it: the
            // shared card title is 13px, the same as the tag, which
            // read backwards
            .child(kit::card_title("kuma-shell").text_size(px(design::TEXT_TITLE)))
            .child(
                div()
                    .text_size(px(design::TEXT_HEADING))
                    .text_color(rgb(crate::theme::current().text))
                    .child(crate::version_tag()),
            )
            .child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text))
                    .child(
                        "The desktop shell: bar, launcher, panels and lock screen, on gpui. \
                         Part of kumaUI alongside Koguma (file manager) and Higuma (kuma-term).",
                    ),
            )
            .children(distro_name().map(|name| {
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text))
                    .child(format!("Running on {name}."))
            }))
            .child(
                div()
                    .id("about-repo")
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().accent))
                    .underline()
                    .cursor_pointer()
                    .on_click(|_, _, cx| kuma_platform::open::url(REPO_URL, cx))
                    .child(REPO_URL),
            )
            .child(
                div()
                    .id("about-issues")
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().accent))
                    .underline()
                    .cursor_pointer()
                    .on_click(|_, _, cx| kuma_platform::open::url(ISSUES_URL, cx))
                    .child(ISSUES_URL),
            )
    }

    /// The weather page: the location query with its resolved match,
    /// and the unit. Enter on the field commits the query and runs
    /// the resolve; the coordinates cache into the settings so the
    /// poll never geocodes.
    fn weather_page(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let weather = self.settings.read(cx).weather.clone();
        let settings_handle = self.settings.clone();
        let location_card = kit::card("weather-location")
            .child(kit::card_title("Location"))
            .child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text_dim))
                    .child("A city with its state, or a postal code."),
            )
            .child(
                div()
                    .id("weather-location-field")
                    .when_some(
                        self.weather_edit.as_ref().map(|edit| edit.focus.clone()),
                        |el, focus| {
                            el.track_focus(&focus)
                                .on_key_down(cx.listener(Self::weather_key))
                        },
                    )
                    .cursor_text()
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.weather_edit.is_some() {
                            return;
                        }
                        let focus = cx.focus_handle();
                        focus.focus(window, cx);
                        this.weather_edit = Some(WeatherEdit {
                            // seeded with the committed query, so
                            // backspace edits what is there
                            text: this.settings.read(cx).weather.query.clone(),
                            focus,
                        });
                        this.weather_resolve = None;
                        cx.notify();
                    }))
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded(px(design::RADIUS_CONTROL))
                    .bg(rgb(crate::theme::current().inset))
                    .border_1()
                    .border_color(rgb(if self.weather_edit.is_some() {
                        crate::theme::current().accent
                    } else {
                        crate::theme::current().divider
                    }))
                    .child(
                        div()
                            .text_size(px(design::TEXT_BODY))
                            .text_color(rgb(if self.weather_edit.is_some() {
                                crate::theme::current().text
                            } else if weather.query.is_empty() {
                                crate::theme::current().text_dim
                            } else {
                                crate::theme::current().text
                            }))
                            .when_some(
                                self.weather_edit.as_ref().map(|edit| edit.text.clone()),
                                |el, text| el.child(text),
                            )
                            .when(self.weather_edit.is_none(), |el| {
                                el.child(if weather.query.is_empty() {
                                    "Click to type a location".to_string()
                                } else {
                                    weather.query.clone()
                                })
                            }),
                    ),
            )
            .children(match (&self.weather_resolve, &weather.resolved) {
                (Some(WeatherResolve::Working), _) => {
                    vec![div()
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(crate::theme::current().text_dim))
                        .child("Resolving...")]
                }
                (Some(WeatherResolve::Failed(err)), _) => {
                    vec![div()
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(crate::theme::URGENT))
                        .child(err.clone())]
                }
                (None, Some(resolved)) => vec![div()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(crate::theme::current().text_dim))
                    .child(format!("Resolved: {}", resolved.label))],
                (None, None) => vec![],
            });
        let fahrenheit = weather.fahrenheit;

        div()
            .id("page-weather")
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    // click-away closes the field without resolving
                    if this.weather_edit.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(location_card)
            .child(crate::controls::toggle_row(
                "weather-fahrenheit",
                "icons/temp.svg",
                "Fahrenheit",
                fahrenheit,
                move |_, _, cx| {
                    settings_handle.update(cx, |settings, cx| {
                        settings.set_weather_fahrenheit(!settings.weather.fahrenheit, cx);
                    });
                },
            ))
            .when(weather.resolved.is_none(), |el| {
                el.child(
                    div()
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(crate::theme::current().text_dim))
                        .child(
                            "The weather widget stays hidden until a location resolves.",
                        ),
                )
            })
    }

    /// The weather field's keys: Enter commits (and starts the
    /// resolve), backspace edits, plain characters type.
    fn weather_key(&mut self, event: &gpui::KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.weather_edit.as_mut() else {
            return;
        };
        match event.keystroke.key.as_str() {
            "enter" => {
                let query = std::mem::take(&mut edit.text).trim().to_string();
                self.weather_edit = None;
                if query.is_empty() {
                    self.settings.update(cx, |settings, cx| {
                        settings.set_weather_location(String::new(), None, cx)
                    });
                    return;
                }
                self.weather_resolve = Some(WeatherResolve::Working);
                cx.notify();
                let query_text = query.clone();
                cx.spawn(async move |this, cx| {
                    let result =
                        cx.background_spawn(async move { crate::weather::geolocate(&query) })
                            .await;
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(resolved) => {
                                this.weather_resolve = None;
                                this.settings.update(cx, |settings, cx| {
                                    settings.set_weather_location(query_text, Some(resolved), cx)
                                });
                            }
                            Err(err) => {
                                this.weather_resolve = Some(WeatherResolve::Failed(format!(
                                    "Resolve failed: {err}"
                                )));
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            "escape" => {
                self.weather_edit = None;
                // the field consumed the cancel: it must not bubble to
                // the panel chrome and close the whole panel with it
                cx.stop_propagation();
                cx.notify();
            }
            "backspace" => {
                edit.text.pop();
                cx.notify();
            }
            "space" => {
                edit.text.push(' ');
                cx.notify();
            }
            // paste a location or a key: modified keys are shortcuts,
            // not text, so the field needs its own arm for them
            "v" if event.keystroke.modifiers.control || event.keystroke.modifiers.platform => {
                if let Some(text) = crate::paste::pasted_text(cx) {
                    edit.text.push_str(&text);
                    cx.notify();
                }
            }
            "u" if event.keystroke.modifiers.control || event.keystroke.modifiers.platform => {
                if !edit.text.is_empty() {
                    edit.text.clear();
                    cx.notify();
                }
            }
            // shift alone is a capital: the key name is the lowercase
            // letter, the shift flag says to raise it. Control and alt
            // stay shortcuts, not text.
            other if other.chars().count() == 1
                && (!event.keystroke.modifiers.modified()
                    || (event.keystroke.modifiers.shift
                        && !event.keystroke.modifiers.control
                        && !event.keystroke.modifiers.alt
                        && !event.keystroke.modifiers.platform)) =>
            {
                if event.keystroke.modifiers.shift {
                    edit.text.push_str(&other.to_uppercase());
                } else {
                    edit.text.push_str(other);
                }
                cx.notify();
            }
            _ => {}
        }
    }


    /// One idle row: icon, name, an on/off toggle, the minute field,
    /// in that order. Off disables the field (the clock is 0); on
    /// again revives the clock at its default. Click the field to
    /// edit; Enter or a click elsewhere applies.
    #[allow(clippy::too_many_arguments)]
    fn idle_number_row(
        &mut self,
        id: &str,
        icon: &'static str,
        name: &str,
        which: EditField,
        seconds: u64,
        default_seconds: u64,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let enabled = seconds > 0;
        let editing = self
            .num_edit
            .as_ref()
            .filter(|edit| edit.which == which && enabled);
        let text = editing
            .map(|edit| edit.text.clone())
            .unwrap_or_else(|| (seconds / 60).to_string());
        let toggle_id = SharedString::from(format!("{id}-enabled"));
        let settings = self.settings.clone();
        div()
            .id(SharedString::from(id))
            .flex()
            .items_center()
            .gap_2()
            .py_1()
            .child(gpui::svg().path(icon).size(px(16.)).text_color(rgb(
                if enabled { crate::theme::current().text } else { crate::theme::current().text_dim },
            )))
            .child(
                div()
                    .flex_1()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(if enabled { crate::theme::current().text } else { crate::theme::current().text_dim }))
                    .child(name.to_string()),
            )
            .child(
                div()
                    .id(toggle_id)
                    .cursor_pointer()
                    .child(crate::controls::toggle_switch(enabled))
                    .on_click(move |_, _, cx| {
                        // toggling off is 0 (Off); on again revives the
                        // clock at its default
                        settings.update(cx, |settings, cx| {
                            let on = match which {
                                EditField::Lock => settings.idle.lock_timeout == 0,
                                EditField::ScreenOff => settings.idle.screen_off_timeout == 0,
                            };
                            let seconds = if on { default_seconds } else { 0 };
                            match which {
                                EditField::Lock => {
                                    settings.set_idle_lock_timeout(seconds, cx)
                                }
                                EditField::ScreenOff => {
                                    settings.set_idle_screen_off_timeout(seconds, cx)
                                }
                            }
                        });
                    }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{id}-field")))
                    .when_some(editing.map(|edit| edit.focus.clone()), |el, focus| {
                        el.track_focus(&focus)
                            .on_key_down(cx.listener(Self::num_edit_key))
                    })
                    .when(enabled, |el| {
                        el.cursor_text().on_click(cx.listener(
                            move |this, _, window, cx| {
                                if this
                                    .num_edit
                                    .as_ref()
                                    .is_some_and(|edit| edit.which == which)
                                {
                                    return;
                                }
                                let focus = cx.focus_handle();
                                focus.focus(window, cx);
                                this.num_edit = Some(NumEdit {
                                    which,
                                    // seeded with the committed minutes,
                                    // so backspace edits what is there
                                    text: (seconds / 60).to_string(),
                                    focus,
                                });
                                cx.notify();
                            },
                        ))
                    })
                    .w(px(72.))
                    .px_2()
                    .py_1()
                    .rounded(px(design::RADIUS_CONTROL))
                    .bg(rgb(crate::theme::current().inset))
                    .border_1()
                    .border_color(rgb(if editing.is_some() { crate::theme::current().accent } else { crate::theme::current().divider }))
                    .child(
                        div()
                            .text_size(px(design::TEXT_BODY))
                            .text_color(rgb(if editing.is_some() {
                                crate::theme::current().text
                            } else if enabled {
                                crate::theme::current().text_dim
                            } else {
                                crate::theme::current().text_dim
                            }))
                            .text_align(gpui::TextAlign::Right)
                            .when(editing.is_some(), |el| el.child(text.clone()))
                            .when(editing.is_none(), |el| {
                                el.child(if enabled {
                                    format!("{} min", seconds / 60)
                                } else {
                                    "Off".to_string()
                                })
                            }),
                    ),
            )
    }

    /// Commit the open idle edit, if any: the digits are minutes, the
    /// settings seam gets seconds. An unparsable field reverts.
    fn commit_num_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.num_edit.take() else {
            return;
        };
        let Ok(minutes) = edit.text.trim().parse::<u64>() else {
            cx.notify();
            return;
        };
        let seconds = minutes * 60;
        let which = edit.which;
        self.settings.update(cx, |settings, cx| match which {
            EditField::Lock => settings.set_idle_lock_timeout(seconds, cx),
            EditField::ScreenOff => settings.set_idle_screen_off_timeout(seconds, cx),
        });
    }

    /// Keys for an open idle edit: digits build the number, Enter
    /// commits, and anything else is ignored while typing.
    fn num_edit_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if key == "enter" {
            self.commit_num_edit(cx);
            return;
        }
        if let Some(edit) = &mut self.num_edit {
            match key {
                "backspace" => {
                    edit.text.pop();
                    cx.notify();
                }
                digit if digit.chars().count() == 1 && digit.as_bytes()[0].is_ascii_digit() && !event.keystroke.modifiers.modified() => {
                    if edit.text.len() < 5 {
                        edit.text.push_str(digit);
                        cx.notify();
                    }
                }
                _ => {}
            }
        }
    }

    /// The widgets page: one row per widget, customs beside built-ins in
    /// one alphabetical list. The switch is the bar: on means it renders,
    /// off means it waits in reserve; the mode pills choose how an
    /// enabled one presents. The pool (shipped, not yet installed) keeps
    /// its own stretch at the bottom, because its action is install
    /// rather than toggle, and it empties as the user installs.
    fn widgets_page(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let mut rows: Vec<(String, WidgetRow)> = crate::settings::WIDGETS
            .iter()
            // the updates widget is kumaOS machinery: where `kuma` is
            // absent it is not a widget anyone can enable, so it is
            // not listed at all
            .filter(|spec| {
                spec.kind != crate::settings::WidgetKind::Updates
                    || crate::updates::kuma_available()
            })
            .map(|spec| (spec.kind.label().to_lowercase(), WidgetRow::Builtin(spec.kind)))
            .collect();
        let pool: Vec<crate::widgets::CustomWidget> = {
            let state = self.widgets.read(cx);
            let user = crate::widgets::user_dir();
            for w in state.widgets() {
                if w.dir.starts_with(&user) {
                    rows.push((w.label.to_lowercase(), WidgetRow::Custom(w.clone())));
                }
            }
            state
                .widgets()
                .iter()
                .filter(|w| !w.dir.starts_with(&user))
                .cloned()
                .collect()
        };
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        div()
            .id("page-widgets")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .overflow_y_scroll()
            .children(rows.iter().map(|(_, row)| match row {
                WidgetRow::Builtin(kind) => self.widget_row(*kind, cx),
                WidgetRow::Custom(manifest) => self.custom_row(manifest, cx),
            }))
            .when(!pool.is_empty(), |el| {
                el.child(self.section_header("Available to install".to_string())).children(
                    pool.iter().map(|w| self.pool_row(w, cx)),
                )
            })
    }

    /// An installed custom widget's row: the manifest's icon (or the
    /// puzzle fallback), the manifest's label, and the placement toggle
    /// and mode pills every widget row carries.
    fn custom_row(
        &self,
        manifest: &crate::widgets::CustomWidget,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let reference = crate::settings::WidgetRef::Custom(manifest.id.clone());
        let position = self.settings.read(cx).position(&reference);
        let enabled = position.is_some();
        let mode = position.map(|(section, index)| {
            (
                section,
                index,
                self.settings.read(cx).widgets(section)[index].mode,
            )
        });
        let icon = manifest.icon.as_ref().and_then(|icon| {
            let key = crate::widgets::icon_key(icon, &manifest.dir);
            // an svg rides the tint pipeline, a raster paints full color
            crate::imaging::resolve_svg(&key)
                .or_else(|| crate::imaging::resolve(&key, 16))
        });
        // the same tint every widget row's icon carries: full text
        // color when enabled, dimmed when not
        let icon_tint = rgb(if enabled {
            crate::theme::current().text
        } else {
            crate::theme::current().text_dim
        });
        div()
            .id(SharedString::from(format!("widget-row-custom-{}", manifest.id)))
            .flex()
            .items_center()
            .gap_2()
            .px_3p5()
            .py_2()
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(crate::theme::current().surface))
            .child(match &icon {
                Some(icon) => match &**icon {
                    crate::imaging::IconImage::Raster(raster) => img(
                        gpui::ImageSource::Render(raster.clone()),
                    )
                    .size(px(16.))
                    .into_any_element(),
                    crate::imaging::IconImage::Svg(bytes) => gpui::svg()
                        .data(bytes)
                        .size(px(16.))
                        .text_color(icon_tint)
                        .into_any_element(),
                },
                None => gpui::svg()
                    .path("icons/puzzle.svg")
                    .size(px(16.))
                    .text_color(icon_tint)
                    .into_any_element(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(if enabled {
                        crate::theme::current().text
                    } else {
                        crate::theme::current().text_dim
                    }))
                    .truncate()
                    .child(manifest.label.clone()),
            )
            .children(mode.map(|(section, index, mode)| {
                self.mode_segmented(
                    &format!("mode-custom-{}", manifest.id),
                    "icons/puzzle.svg",
                    crate::settings::MODES_DATA,
                    mode,
                    section,
                    index,
                    cx,
                )
            }))
            .child({
                let id = manifest.id.clone();
                div()
                    .id(SharedString::from(format!(
                        "widget-toggle-custom-{}",
                        manifest.id
                    )))
                    .p_1()
                    .cursor_pointer()
                    .child(crate::controls::toggle_switch(enabled))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings
                            .update(cx, |settings, cx| {
                                let reference = crate::settings::WidgetRef::Custom(id.clone());
                                match settings.position(&reference) {
                                    Some((section, index)) => {
                                        settings.remove(section, index, cx)
                                    }
                                    None => settings.add(reference, cx),
                                }
                            });
                    }))
            })
    }

    /// A pool widget not yet installed: the label plus an install
    /// button that copies the directory into the user's widgets dir.
    /// The watcher sees the copy and the row becomes a full one.
    fn pool_row(
        &self,
        manifest: &crate::widgets::CustomWidget,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id(SharedString::from(format!("widget-row-pool-{}", manifest.id)))
            .flex()
            .items_center()
            .gap_2()
            .px_3p5()
            .py_2()
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(crate::theme::current().surface))
            .child(
                gpui::svg()
                    .path("icons/puzzle.svg")
                    .size(px(16.))
                    .text_color(rgb(crate::theme::current().text_dim)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(crate::theme::current().text_dim))
                    .truncate()
                    .child(format!("{} (available to install)", manifest.label)),
            )
            .child({
                let id = manifest.id.clone();
                div()
                    .id(SharedString::from(format!(
                        "widget-install-{}",
                        manifest.id
                    )))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_size(px(design::TEXT_SMALL))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(crate::theme::current().accent))
                    .bg(rgb(crate::theme::current().inset))
                    .hover(|style| {
                        style.bg(rgb(crate::theme::current().accent))
                            .text_color(rgb(crate::theme::current().accent_text))
                    })
                    .cursor_pointer()
                    .child("Install")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.widgets.update(cx, |state, _| {
                            let snapshot: Vec<crate::widgets::CustomWidget> =
                                state.widgets().to_vec();
                            if let Some(manifest) = snapshot.iter().find(|w| w.id == id)
                                && let Err(err) = crate::widgets::install(manifest)
                            {
                                log::error!("installing widget {:?} failed: {err}", manifest.id);
                            }
                        });
                    }))
            })
    }

    fn widget_row(
        &self,
        kind: crate::settings::WidgetKind,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let reference = crate::settings::WidgetRef::Builtin(kind);
        let position = self.settings.read(cx).position(&reference);
        let enabled = position.is_some();
        let icon_path = match kind.icon_spec() {
            Some(crate::settings::WidgetIconSpec::Path(path)) => path,
            _ => "icons/puzzle.svg",
        };
        let mode = position.map(|(section, index)| {
            (
                section,
                index,
                self.settings.read(cx).widgets(section)[index].mode,
            )
        });
        div()
            .id(SharedString::from(format!("widget-row-{kind:?}")))
            .flex()
            .items_center()
            .gap_2()
            .px_3p5()
            .py_2()
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(crate::theme::current().surface))
            .child(
                gpui::svg()
                    .path(match kind.icon_spec() {
                        Some(crate::settings::WidgetIconSpec::Path(path)) => path,
                        _ => "icons/puzzle.svg",
                    })
                    .size(px(16.))
                    .text_color(rgb(if enabled { crate::theme::current().text } else { crate::theme::current().text_dim })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(if enabled { crate::theme::current().text } else { crate::theme::current().text_dim }))
                    .child(div().truncate().child(kind.label()))
                    .children(kind.shows_when().map(|when| {
                        div()
                            .text_size(px(design::TEXT_SMALL))
                            .text_color(rgb(crate::theme::current().text_dim))
                            .truncate()
                            .child(when)
                    })),
            )
            // the pill set a widget offers comes from the registry:
            // the clock gets faces, the chips get icon shapes, and a
            // single-option widget shows no pills at all
            .children(mode.and_then(|(section, index, mode)| {
                let modes = kind.modes();
                (modes.len() > 1).then(|| {
                    self.mode_segmented(
                        &format!("mode-{kind:?}"),
                        icon_path,
                        modes,
                        mode,
                        section,
                        index,
                        cx,
                    )
                })
            }))
            .child(
                div()
                    .id(SharedString::from(format!("widget-toggle-{kind:?}")))
                    .p_1()
                    .cursor_pointer()
                    .child(crate::controls::toggle_switch(enabled))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings
                            .update(cx, |settings, cx| {
                                let reference = crate::settings::WidgetRef::Builtin(kind);
                                match settings.position(&reference) {
                                    Some((section, index)) => {
                                        settings.remove(section, index, cx)
                                    }
                                    None => settings.add(reference, cx),
                                }
                            });
                    })),
            )
    }

    /// The ordering page: the bar mirrored as three columns of chips.
    /// Placement and order are drag and drop: a chip dropped on another
    /// takes its place (its lower half lands after it), a chip dropped
    /// on a column's empty stretch appends.
    fn ordering_page(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        div()
            .id("page-ordering")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, _| this.drop_preview = None),
            )
            .child(
                div().id("widget-columns").flex().gap_2().children(
                    SECTIONS
                        .iter()
                        .map(|&section| self.section_list(section, cx)),
                ),
            )
            .child(
                div().text_size(px(design::TEXT_SMALL)).text_color(rgb(crate::theme::current().text_dim)).child(
                    "Drag between sections to place them; drop on a chip to slot it before.",
                ),
            )
    }

    fn section_header(&self, label: String) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(px(design::TEXT_LABEL))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(crate::theme::current().text_dim))
                    .child(label.to_uppercase()),
            )
            .child(div().flex_1().h(px(1.)).bg(rgba(crate::theme::current().divider_soft)))
    }

    /// The insertion indicator: the accent line a drag leaves between
    /// chips, saying where the widget will land.
    fn drop_line(&self) -> Div {
        div().w_full().h(px(2.)).rounded_full().bg(rgb(crate::theme::current().accent))
    }

    fn section_list(&self, section: Section, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let settings = self.settings.read(cx).clone();
        let count = settings.widgets(section).len();
        let dragging = cx.has_active_drag();
        let preview = self.drop_preview;
        div()
            .id(SharedString::from(format!("section-{section:?}")))
            .flex()
            .flex_col()
            .gap_1p5()
            .flex_1()
            .min_w_0()
            .min_h(px(64.))
            .child(self.section_header(format!("{section:?}")))
            .children(
                settings
                    .widgets(section)
                    .iter()
                    .enumerate()
                    .flat_map(|(index, widget)| {
                        let mut items: Vec<gpui::AnyElement> = Vec::new();
                        if dragging && preview == Some((section, index)) {
                            items.push(self.drop_line().into_any_element());
                        }
                        items.push(
                            self.widget_chip(section, index, widget.kind.clone(), cx)
                                .into_any_element(),
                        );
                        items
                    }),
            )
            .when(dragging && preview == Some((section, count)), |el| {
                el.child(self.drop_line())
            })
            .when(settings.widgets(section).is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(crate::theme::current().text_dim))
                        .child("no widgets: drop one here"),
                )
            })
            // the column's own stretch appends at the end; its capture
            // listener fires before the chips', so a chip overwrites it.
            // The bounds check keeps other columns' moves from claiming
            // this stretch: drag move handlers run for every move on the
            // drag path, hovered or not
            .on_drag_move(
                cx.listener(
                    move |this, event: &DragMoveEvent<WidgetDrag>, _, cx| {
                        if !event.bounds.contains(&event.event.position) {
                            return;
                        }
                        this.drop_preview = Some((section, count));
                        cx.notify();
                    },
                ),
            )
            .on_drop(cx.listener(move |this, drag: &WidgetDrag, _, cx| {
                this.settings.update(cx, |settings, cx| {
                    settings.move_widget(drag.from, drag.index, section, count, cx);
                });
                this.drop_preview = None;
            }))
    }

    fn widget_chip(
        &self,
        section: Section,
        index: usize,
        kind: crate::settings::WidgetRef,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let tag = |name: &str| format!("{name}-{section:?}-{index}");
        kit::card(tag("chip"))
            .px_2()
            .py_1p5()
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(design::TEXT_SMALL))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(crate::theme::current().text))
                    .truncate()
                    .child(kind.label()),
            )
            .on_drag(
                WidgetDrag {
                    kind,
                    from: section,
                    index,
                },
                |drag, _, _, cx| {
                    cx.new(|_| WidgetDragGhost {
                        label: drag.kind.label().to_string(),
                    })
                },
            )
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<WidgetDrag>, _, cx| {
                    // gpui delivers drag moves to every element on the drag
                    // path in paint order, hovered or not, so the last chip
                    // painted (in the right section) would own the preview on
                    // every move unless each chip vouches for its own bounds
                    if !event.bounds.contains(&event.event.position) {
                        return;
                    }
                    // the chip's lower half means "land after it"
                    let midline = event.bounds.origin.y + event.bounds.size.height / 2.;
                    let after = event.event.position.y > midline;
                    this.drop_preview = Some((section, index + usize::from(after)));
                    cx.notify();
                }),
            )
            // a drop on a chip applies the standing preview: this chip's
            // place, or the line under its lower half
            .on_drop(cx.listener(move |this, drag: &WidgetDrag, _, cx| {
                if let Some(to) = this.drop_preview.take() {
                    this.settings.update(cx, |settings, cx| {
                        settings.move_widget(drag.from, drag.index, to.0, to.1, cx);
                    });
                }
            }))
    }

    /// The mode control: three glyph buttons, the active mode lit.
    /// Icons instead of the text pills: a column chip has no width to
    /// spare, and the glyphs read at a glance. Hover names them.
    /// The mode control: three pills that preview the answer instead
    /// of naming it. Icon shows the widget's own glyph, icon+text adds
    /// "Aa" beside it, text is "Aa" alone; what you click is what the
    /// widget renders.
    fn mode_segmented(
        &self,
        id: &str,
        icon_path: &'static str,
        modes: &'static [WidgetMode],
        current: WidgetMode,
        section: Section,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id(SharedString::from(format!("mode-{id}")))
            .flex()
            .gap_0p5()
            .p_0p5()
            .rounded_sm()
            .bg(rgb(crate::theme::current().inset))
            .children(
                modes.iter().copied().map(|mode| {
                    let active = mode == current;
                    div()
                        .id(SharedString::from(format!("mode-{id}-{mode:?}")))
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(if active { crate::theme::current().accent } else { crate::theme::current().inset }))
                        .hover(|style| style.bg(rgb(if active { crate::theme::current().accent } else { crate::theme::current().surface })))
                        .tooltip(kit::text_tooltip(mode.label().into()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.settings.update(cx, |settings, cx| {
                                settings.set_mode(section, index, mode, cx)
                            });
                        }))
                        .when(matches!(mode, WidgetMode::Icon | WidgetMode::IconText), |el| {
                            el.child(
                                gpui::svg()
                                    .path(icon_path)
                                    .size(px(12.))
                                    .text_color(rgb(if active { crate::theme::current().accent_text } else { crate::theme::current().text_dim })),
                            )
                        })
                        .when(mode != WidgetMode::Icon, |el| match mode.pill_icon() {
                            // a mode with a mark of its own wears it
                            // instead of the Aa
                            Some(path) => el.child(
                                gpui::svg()
                                    .path(path)
                                    .size(px(12.))
                                    .text_color(rgb(if active { crate::theme::current().accent_text } else { crate::theme::current().text_dim })),
                            ),
                            None => el.child(
                                div()
                                    .text_size(px(design::TEXT_LABEL))
                                    .line_height(px(12.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(rgb(if active { crate::theme::current().accent_text } else { crate::theme::current().text_dim }))
                                    .child("Aa"),
                            ),
                        })
                }),
            )
    }

    fn backgrounds_page(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let background = self.settings.read(cx).background.clone();
        let mut entries = vec![("default".to_string(), crate::settings::default_wallpaper())];
        entries.extend(crate::settings::background_images(&background.folder));

        for (_, path) in entries.clone() {
            self.ensure_thumb(path, cx);
        }

        div()
            .id("page-backgrounds")
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .child(
                kit::card("backgrounds-folder").child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(design::TEXT_SMALL))
                                .text_color(rgb(crate::theme::current().text_dim))
                                .truncate()
                                .child(format!("Folder: {}", background.folder.display())),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(kit::button(
                                    "pick-folder",
                                    "Choose folder",
                                    Some("icons/image.svg"),
                                    ButtonVariant::Primary,
                                    cx.listener(|this, _, _, cx| {
                                        let settings = this.settings.clone();
                                        cx.spawn(async move |this, cx| {
                                            let picked = cx
                                                .background_spawn(
                                                    async move { pick_folder().await },
                                                )
                                                .await;
                                            match picked {
                                                Ok(Some(folder)) => {
                                                    settings.update(cx, |settings, cx| {
                                                        settings.set_background_folder(folder, cx)
                                                    });
                                                    this.update(cx, |this, cx| {
                                                        this.thumbs.clear();
                                                        cx.notify();
                                                    })
                                                    .ok();
                                                }
                                                Ok(None) => {}
                                                Err(err) => {
                                                    log::error!("folder picker failed: {err:#}")
                                                }
                                            }
                                        })
                                        .detach();
                                    }),
                                ))
                                .child(kit::button(
                                    "reload-config",
                                    "Reload config",
                                    Some("icons/refresh.svg"),
                                    ButtonVariant::Ghost,
                                    cx.listener(|this, _, _, cx| {
                                        this.thumbs.clear();
                                        this.settings
                                            .update(cx, |settings, cx| settings.reload(cx));
                                    }),
                                )),
                        ),
                ),
            )
            .child(kit::setting_row(
                "Rotate",
                self.segmented(
                    "rotate",
                    &ROTATIONS,
                    background.rotate_minutes,
                    |minutes| {
                        if minutes == 0 {
                            "Off".to_string()
                        } else {
                            format!("{minutes} min")
                        }
                    },
                    |settings, minutes, cx| settings.set_background_rotate(minutes, cx),
                    cx,
                ),
            ))
            .child(crate::controls::toggle_row(
                "theme-derived",
                "icons/sun.svg",
                "Derive colors from wallpaper",
                self.settings.read(cx).theme.wallpaper_derived,
                cx.listener(|this, _, _, cx| {
                    this.settings.update(cx, |settings, cx| {
                        settings.set_theme_derived(!settings.theme.wallpaper_derived, cx);
                    });
                    this.thumbs.clear();
                    cx.notify();
                }),
            ))
            .when(
                self.settings.read(cx).theme.wallpaper_derived,
                |el| {
                    // the flavor only means something while the theme
                    // derives: with the flag off the constants apply,
                    // and an inert control would just invite the click
                    el.child(kit::setting_row(
                        "Flavor",
                        self.segmented(
                            "theme-flavor",
                            &[
                                crate::palette::Flavor::Faithful,
                                crate::palette::Flavor::Vibrant,
                            ],
                            self.settings.read(cx).theme.flavor,
                            |flavor| format!("{flavor:?}"),
                            |settings, flavor: crate::palette::Flavor, cx| {
                                settings.set_theme_flavor(flavor, cx);
                            },
                            cx,
                        ),
                    ))
                },
            )
            .child(
                div().id("gallery").grid().grid_cols(3).gap_2().children(
                    entries
                        .into_iter()
                        .map(|(name, path)| self.background_tile(name, path, cx)),
                ),
            )
    }

    fn ensure_thumb(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.thumbs.contains_key(&path) {
            return;
        }
        self.thumbs.insert(path.clone(), None);
        let (lane, release) = decode_lane();
        let lane = lane.clone();
        cx.spawn(async move |this, cx| {
            // a slot first, or the burst stacks up
            if lane.send(()).await.is_err() {
                return;
            }
            let path_for_task = path.clone();
            let thumb = cx
                .background_spawn(async move { load_thumb(path_for_task) })
                .await;
            // the slot back, whether the decode produced anything
            let _ = release.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.thumbs.insert(path, thumb);
                cx.notify();
            });
        })
        .detach();
    }

    fn background_tile(
        &self,
        name: String,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let background = self.settings.read(cx).background.clone();
        let selected = background.current == name;
        let thumb = self.thumbs.get(&path).cloned().flatten();
        let has_thumb = thumb.is_some();
        let is_default = name == "default";
        let label = if is_default {
            "System".to_string()
        } else {
            name.trim_end_matches(".jpg")
                .trim_end_matches(".png")
                .to_string()
        };
        div()
            .id(SharedString::from(format!("bg-{name}")))
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .id(SharedString::from(format!("bg-img-{name}")))
                    .h(px(88.))
                    .w_full()
                    .rounded_sm()
                    .overflow_hidden()
                    .border_2()
                    .border_color(rgb(if selected { crate::theme::current().accent } else { crate::theme::current().divider }))
                    .when_some(thumb, |el, thumb| {
                        el.child(
                            img(gpui::ImageSource::Render(thumb))
                                .object_fit(ObjectFit::Cover)
                                .size_full(),
                        )
                    })
                    .when(!has_thumb, |el| el.bg(rgb(crate::theme::current().inset)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let name = name.clone();
                        this.settings
                            .update(cx, |settings, cx| settings.set_background(name, cx));
                    }))
                    .cursor_pointer(),
            )
            .child(
                div()
                    .text_size(px(design::TEXT_LABEL))
                    .text_color(rgb(if selected { crate::theme::current().text } else { crate::theme::current().text_dim }))
                    .truncate()
                    .child(label),
            )
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // the pane header names the page and rides above the pane body
        // alone, never above the sidebar: the nostr panel's arrangement,
        // kit::tabbed_pane's default for every panel with tabs. The
        // sidebar holds the identity (Settings), the pane says where
        // in it you are
        let header = kit::pane_header(self.page.label());

        let sidebar = div()
            .id("sidebar")
            .w(px(48.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .children(Page::ALL.iter().map(|&page| {
                kit::rail_tab(
                    format!("nav-{page:?}"),
                    page.icon(),
                    page.label(),
                    self.page == page,
                    None,
                    move |_, _, cx| choose_page(page, cx),
                )
            }));

        let content = div()
            .id("content")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .when(self.page == Page::Bar, |el| el.child(self.bar_page(cx)))
            .when(self.page == Page::Widgets, |el| {
                el.child(self.widgets_page(cx))
            })
            .when(self.page == Page::Ordering, |el| {
                el.child(self.ordering_page(cx))
            })
            .when(self.page == Page::Dock, |el| el.child(self.dock_page(cx)))
            .when(self.page == Page::Displays, |el| {
                el.child(self.displays_page(cx))
            })
            .when(self.page == Page::Notifications, |el| {
                el.child(self.dnd_section(cx))
            })
            .when(self.page == Page::Idle, |el| el.child(self.idle_page(cx)))
            .when(self.page == Page::Backgrounds, |el| {
                el.child(self.backgrounds_page(cx))
            })
            .when(self.page == Page::Weather, |el| {
                el.child(self.weather_page(cx))
            })
            .when(self.page == Page::NightLight, |el| {
                el.child(self.night_light_page(cx))
            })
            .when(self.page == Page::About, |el| el.child(self.about_page(cx)));

        crate::panel::chrome(
            self.geometry,
            window,
            cx,
            div()
                .id("settings-panel")
                .size_full()
                .flex()
                .flex_row()
                .gap_3()
                .px(px(12.))
                .pt(px(10.))
                .pb(px(12.))
                .track_focus(&self.focus_handle)
                .child(sidebar)
                .child(div().w(px(1.)).bg(rgba(crate::theme::current().divider_soft)))
                .child(kit::tabbed_pane(header, content)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_handles_escapes() {
        assert_eq!(
            percent_decode_path("file:///home/m/My%20Wallpapers"),
            Some(PathBuf::from("/home/m/My Wallpapers"))
        );
        assert_eq!(
            percent_decode_path("/plain/path"),
            Some(PathBuf::from("/plain/path"))
        );
        assert_eq!(
            percent_decode_path("file:///truncated%2"),
            Some(PathBuf::from("/truncated%2"))
        );
        // an authority is a remote host: no local path exists, and the
        // old fallthrough read it as a relative one
        assert_eq!(percent_decode_path("file://otherhost/wallpapers"), None);
    }

    #[test]
    fn os_release_pretty_name_parses() {
        assert_eq!(
            os_release_name("NAME=Fedora\nPRETTY_NAME=\"Fedora Linux 44\"\n"),
            Some("Fedora Linux 44".to_string())
        );
        // unquoted and padded: trimmed, not stripped of inner spaces
        assert_eq!(
            os_release_name("PRETTY_NAME= Arch Linux \n"),
            Some("Arch Linux".to_string())
        );
        // missing key or empty value: no line at all
        assert_eq!(os_release_name("NAME=X\nID=x\n"), None);
        assert_eq!(os_release_name("PRETTY_NAME=\"\"\n"), None);
    }
}

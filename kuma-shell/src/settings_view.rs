mod widgets_page;

use kuma_platform::design;
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use gpui::{
    Context, Div, DragMoveEvent, Entity, FocusHandle, ObjectFit, Render, RenderImage, SharedString,
    Window, div, img, prelude::*, px, rgb, rgba,
};

use crate::keys::{Follow, KeyTarget as _};
use crate::panel::PanelGeometry;
use crate::panel_kit::{self as kit, ButtonVariant};
use crate::settings::{
    BarAlign, BarPosition, BarRadius, BarWidth, Corner, Settings,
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

/// A page of the settings panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Bar,
    Widgets,
    Dock,
    Displays,
    Idle,
    Backgrounds,
    About,
}

/// The menu of pages, the page's title, and the panel at its tallest.
const MENU_WIDTH: f32 = 152.;
const PAGE_TITLE: f32 = 24.;
const MAX_HEIGHT: f32 = 672.;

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
            Page::Dock => "Dock",
            Page::Displays => "Displays",
            Page::Idle => "Idle",
            Page::Backgrounds => "Wallpapers",
            Page::About => "About",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Bar => "icons/bar.svg",
            Page::Widgets => "icons/widgets.svg",
            Page::Dock => "icons/dock.svg",
            Page::Displays => "icons/monitor.svg",
            Page::Idle => "icons/clock.svg",
            Page::Backgrounds => "icons/image.svg",
            Page::About => "icons/info.svg",
        }
    }

    /// Its name in `kuma-shell msg settings <page>`. Keybinds hold
    /// these, so a new label leaves them alone.
    pub fn name(self) -> &'static str {
        match self {
            Page::Bar => "bar",
            Page::Widgets => "widgets",
            Page::Dock => "dock",
            Page::Displays => "displays",
            Page::Idle => "idle",
            Page::Backgrounds => "wallpapers",
            Page::About => "about",
        }
    }

    pub fn named(name: &str) -> Option<Page> {
        Page::ALL.into_iter().find(|page| page.name().eq_ignore_ascii_case(name))
    }

    pub const ALL: [Page; 7] = [
        Page::Bar,
        Page::Widgets,
        Page::Dock,
        Page::Displays,
        // scripts/memory-probe.sh clicks Wallpapers, the sixth
        Page::Idle,
        Page::Backgrounds,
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

struct PinDrag {
    id: String,
    label: String,
}

/// What follows the pointer while a pinned app is dragged.
struct PinDragGhost {
    label: String,
}

impl Render for PinDragGhost {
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

/// An open idle edit: the digits typed so far and the field's focus.
/// Nothing is written until Enter commits the whole number.
struct NumEdit {
    which: EditField,
    text: String,
    focus: FocusHandle,
}

pub struct SettingsView {
    settings: Entity<Settings>,
    /// The user-made widgets' runner: the custom section of the widgets
    /// page reads its discovery snapshot, and an install landing on
    /// disk re-renders the page through this entity's notify.
    widgets: Entity<crate::widgets::CustomWidgets>,
    focus_handle: FocusHandle,
    /// Around the open page, for a way into it from the menu.
    page_focus: FocusHandle,
    /// One for each page, which keeps its place.
    follow: [Follow; Page::ALL.len()],
    geometry: PanelGeometry,
    page: Page,
    widgets_page: widgets_page::WidgetsPage,
    thumbs: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    /// the idle field being edited, if any
    num_edit: Option<NumEdit>,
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
        if let Some(prompt) = crate::display_prompt::shared(cx) {
            cx.observe(&prompt, |this, prompt, cx| {
                if this.page == Page::Displays && !prompt.read(cx).busy() {
                    this.probe_soon(cx);
                }
                cx.notify();
            })
            .detach();
        }
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        cx.observe_global::<LastPage>(|this, cx| this.page_chosen(cx)).detach();
        let view = Self {
            settings,
            widgets,
            focus_handle,
            page_focus: cx.focus_handle(),
            follow: Default::default(),
            geometry,
            // reopen on the page a person left: the panel view is
            // rebuilt per open, the memory outlives it (the nostr
            // panel remembers its tab the same way)
            page: last_page(cx),
            widgets_page: Default::default(),
            thumbs: HashMap::new(),
            num_edit: None,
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
        self.widgets_page.close_menu();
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
            .flex_none()
            .gap(px(design::SPACE_XS))
            .p(px(design::SPACE_XS))
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(crate::theme::current().inset))
            .children(options.iter().map(|&option| {
                let active = option == current;
                let on_pick = on_pick.clone();
                let segment = div()
                    .id(SharedString::from(format!("seg-{id}-{option:?}")))
                    .h(px(28.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(design::RADIUS_CONTROL))
                    .text_size(px(design::TEXT_BODY))
                    .bg(rgb(if active { crate::theme::current().accent } else { crate::theme::current().inset }))
                    .text_color(rgb(if active { crate::theme::current().accent_text } else { crate::theme::current().text }))
                    .when(active, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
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
                    .key_stop()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings
                            .update(cx, |settings, cx| on_pick(settings, option, cx));
                    }))
            }))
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
                "Gap from the screen edge",
                self.segmented(
                    "offset",
                    &OFFSETS,
                    bar.offset_top,
                    |v| if v == 0. { "None".to_string() } else { format!("{v}") },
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
                    "Alignment",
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
                "Corner size",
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
            .child(crate::controls::toggle_row_with_note(
                "toggle-quick-settings",
                "icons/sliders.svg",
                "Quick settings button",
                "The Status widget replaces it",
                bar.quick_settings,
                cx.listener(|this, _, _, cx| {
                    this.settings
                        .update(cx, |settings, cx| settings.toggle_quick_settings(cx));
                }),
            ))
    }

    /// One button per corner, drawn as that corner.
    fn corner_toggles(&self, cx: &mut Context<Self>) -> Div {
        let theme = crate::theme::current();
        let on = self.settings.read(cx).bar.corners;
        let corners = [
            ("Top left", Corner::TopLeft, on.top_left),
            ("Top right", Corner::TopRight, on.top_right),
            ("Bottom left", Corner::BottomLeft, on.bottom_left),
            ("Bottom right", Corner::BottomRight, on.bottom_right),
        ];
        div()
            .flex()
            .flex_none()
            .gap(px(design::SPACE_XS))
            .p(px(design::SPACE_XS))
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(theme.inset))
            .children(corners.map(|(name, corner, on)| {
                let shape = div()
                    .size(px(12.))
                    .border_color(rgb(if on { theme.accent_text } else { theme.text }));
                let round = px(design::RADIUS_CONTROL);
                let shape = match corner {
                    Corner::TopLeft => shape.border_t_2().border_l_2().rounded_tl(round),
                    Corner::TopRight => shape.border_t_2().border_r_2().rounded_tr(round),
                    Corner::BottomLeft => shape.border_b_2().border_l_2().rounded_bl(round),
                    Corner::BottomRight => shape.border_b_2().border_r_2().rounded_br(round),
                };
                div()
                    .id(name)
                    .w(px(36.))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(design::RADIUS_CONTROL))
                    .cursor_pointer()
                    .when(on, |el| el.bg(rgb(theme.accent)))
                    .when(!on, |el| el.hover(|el| el.bg(rgb(crate::theme::current().surface))))
                    .tooltip(kit::text_tooltip(name.into()))
                    .child(shape)
                    .key_stop()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings
                            .update(cx, |settings, cx| settings.toggle_corner(corner, cx));
                    }))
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
                        cx.new(|_| PinDragGhost { label: drag.label.clone() })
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
            |hide| if hide { "Auto-hide" } else { "Always" }.to_string(),
            |settings, hide, cx| settings.set_dock_auto_hide(hide, cx),
            cx,
        );
        let windows_segmented = self.segmented(
            "dock-windows",
            &[false, true],
            this_workspace,
            |this| if this { "This workspace" } else { "Every workspace" }.to_string(),
            |settings, this, cx| settings.set_dock_this_workspace(this, cx),
            cx,
        );
        let screens_segmented = self.segmented(
            "dock-screens",
            &[false, true],
            choose,
            |choose| if choose { "Choose" } else { "All" }.to_string(),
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
                "Dock",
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
                    .child(format!("The bar is on the {} edge.", bar.label().to_lowercase())),
            )
            .child(kit::setting_row("Size", size_segmented))
            .child(kit::setting_row("Show the dock", show_segmented))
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

    /// Whether a display change is waiting for an answer.
    fn display_busy(cx: &gpui::App) -> bool {
        crate::display_prompt::shared(cx).is_some_and(|prompt| prompt.read(cx).busy())
    }

    /// Apply one display setting live, then persist the delta. One that
    /// could hide a screen is saved only once it is kept, and nothing
    /// else can change until then. The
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
        if Self::display_busy(cx) {
            return;
        }
        self.displays_note = None;
        if pin.asks() {
            // without the prompt there would be no way back
            if let Some(prompt) = crate::display_prompt::shared(cx) {
                self.displays_error = None;
                self.store_error = None;
                self.displays_arm = None;
                // it tells this view, which is being updated
                cx.defer(move |cx| crate::display_prompt::begin(&prompt, output, pin, cx));
            }
            return;
        }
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
        if Self::display_busy(cx) {
            return;
        }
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
                    "Changing displays here needs niri.",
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
                "Your changes are in use, but could not be saved: {err}"
            )));
        }
        if let Some(note) = &self.displays_note {
            page = page.child(error_line(note));
        }
        let prompt = crate::display_prompt::shared(cx);
        if let Some(message) = prompt.as_ref().and_then(|prompt| prompt.read(cx).message()) {
            page = page.child(error_line(message));
        }
        let busy = Self::display_busy(cx);
        if busy {
            page = page.child(kit::card_note("Waiting for the last change."));
        }
        if outputs.is_empty() && self.displays_error.is_none() {
            if self.displays_probed {
                page = page.child(kit::empty_state(
                    "icons/monitor.svg",
                    "No displays",
                    "Nothing is connected right now.",
                ));
            } else {
                page = page.child(kit::card_note("Looking for displays…"));
            }
        }
        page.children(outputs.iter().map(|output| {
            self.display_card(output, cx).when(busy, |card| card.opacity(0.5))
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
            .key_stop()
            .on_click(cx.listener(move |this, _, _, cx| {
                // backstop for a stale render: the card hides this row
                // when switching the output off would blank the session,
                // but the probe can move between render and click; the
                // note clears on the next apply
                if enabled
                    && crate::displays::would_leave_no_display(&this.displays, &name)
                {
                    this.displays_note = Some(format!(
                        "{name} can't be turned off: it is the only display that is on"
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
        .key_stop()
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
                "Reset?",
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
                                    "The screens turn off before the computer locks.",
                                ),
                        )
                    })
                },
            )
    }

    /// The about page: what is running and where it lives. Static on
    /// purpose: nothing here reads state, so it renders the same on
    /// any day.
    fn about_page(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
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
                    .key_stop()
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
                    .key_stop()
                    .on_click(|_, _, cx| kuma_platform::open::url(ISSUES_URL, cx))
                    .child(ISSUES_URL),
            )
            .child(div().flex().child(kit::button(
                "reload-settings",
                "Reload the settings file",
                Some("icons/refresh.svg"),
                ButtonVariant::Ghost,
                cx.listener(|this, _, _, cx| {
                    this.thumbs.clear();
                    this.settings.update(cx, |settings, cx| settings.reload(cx));
                }),
            )))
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
                    .p(px(6.))
                    .rounded(px(design::RADIUS_CONTROL))
                    .cursor_pointer()
                    .child(crate::controls::toggle_switch(enabled))
                    .key_stop()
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
                        el.cursor_text().key_stop().on_click(cx.listener(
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
        if crate::keys::is_arrow(&event.keystroke) {
            cx.stop_propagation();
            return;
        }
        // Tab goes on to move, with the number kept
        if key == "enter" || key == "tab" {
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

    /// The insertion indicator: the accent line a drag leaves between
    /// chips, saying where the widget will land.
    fn drop_line(&self) -> Div {
        div().w_full().h(px(2.)).rounded_full().bg(rgb(crate::theme::current().accent))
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
                                )),
                        ),
                ),
            )
            .child(kit::setting_row(
                "Change wallpaper",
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
                "Use colors from the wallpaper",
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
                        "Color style",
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
                    // the picture would cover the outline
                    .key_target()
                    .focus_visible(|el| el.border_color(rgb(crate::theme::current().text)))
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
        let theme = crate::theme::current();
        let menu = div()
            .w(px(MENU_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(design::SPACE_XS))
            .children(Page::ALL.map(|page| {
                let current = self.page == page;
                let color = rgb(if current { theme.accent } else { theme.text });
                div()
                    .id(SharedString::from(format!("nav-{page:?}")))
                    .h(px(40.))
                    .flex_none()
                    .px(px(design::SPACE_MD))
                    .flex()
                    .items_center()
                    .gap(px(design::SPACE_MD))
                    .rounded(px(design::RADIUS_CONTROL))
                    .cursor_pointer()
                    .when(current, |el| {
                        el.bg(rgb(theme.surface)).font_weight(gpui::FontWeight::SEMIBOLD)
                    })
                    .hover(|el| el.bg(rgb(crate::theme::current().surface)))
                    .text_size(px(design::TEXT_BODY))
                    .text_color(color)
                    .child(
                        gpui::svg()
                            .path(page.icon())
                            .size(px(18.))
                            .flex_none()
                            .text_color(color),
                    )
                    .child(page.label())
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.key == "right" {
                            this.page_focus.focus(window, cx);
                            window.focus_next(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .key_stop()
                    .on_click(move |_, _, cx| choose_page(page, cx))
            }));

        // as tall as its contents, up to what fits the screen
        let bar = self.settings.read(cx).bar.height;
        let tallest = MAX_HEIGHT.min(f32::from(window.viewport_size().height) - bar - 24.);
        let room = (tallest - 2. * design::SPACE_XL - PAGE_TITLE - design::SPACE_MD).max(200.);
        // a panel takes clicks only where it is, so pages with lists
        // that open over them keep all the room there is
        let follow = self.follow[self.page as usize].clone();
        let page = match self.page {
            Page::Bar => self.bar_page(cx).flex_none().max_h(px(room)),
            Page::Widgets => self.widgets_page(room, cx),
            Page::Dock => self.dock_page(cx).flex_none().max_h(px(room)),
            Page::Displays => self
                .displays_page(cx)
                .flex_none()
                .max_h(px(room))
                .when(crate::displays::available(), |el| el.h(px(room))),
            Page::Idle => self.idle_page(cx).flex_none().max_h(px(room)),
            Page::Backgrounds => self.backgrounds_page(cx).flex_none().h(px(room)),
            Page::About => self.about_page(cx).flex_none(),
        };
        let page = match self.page {
            // its list scrolls inside it
            Page::Widgets => page,
            _ => follow.keep(page),
        };
        let content = div()
            .id("settings-panel")
            .track_focus(&self.focus_handle)
            .flex()
            .gap(px(design::SPACE_XL))
            .p(px(design::SPACE_XL))
            .child(menu)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(design::SPACE_MD))
                    .track_focus(&self.page_focus)
                    .child(kit::pane_header(self.page.label()).h(px(PAGE_TITLE)))
                    .child(page),
            );

        let view = cx.weak_entity();
        let measured = crate::panel::MeasureHeight::new(content, move |height, _window, cx| {
            let Some(view) = view.upgrade() else {
                return;
            };
            view.update(cx, |this, cx| {
                if (this.geometry.height - height).abs() > 0.5 {
                    this.geometry.height = height;
                    cx.notify();
                }
            });
        });
        crate::panel::chrome(self.geometry, window, cx, measured)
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

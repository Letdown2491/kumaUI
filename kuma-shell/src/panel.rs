use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

use gpui::{
    AnyElement, App, Bounds, Context, DisplayId, Div, Element, ElementId, Global, GlobalElementId,
    InspectorElementId, KeyDownEvent, LayoutId, Pixels, Render, Size, Stateful, Style, Window,
    WindowOptions, div, layer_shell::KeyboardInteractivity, point, prelude::*, px, rgba, size, svg,
};

use crate::surfaces::display_key;

pub const COVE: f32 = 16.;
pub const CORNER_RADIUS: f32 = kuma_platform::design::RADIUS_SURFACE;
/// A detached panel's distance from its owner and the screen edges.
const DETACHED_GAP: f32 = kuma_platform::design::SPACE_SM;

/// Which edge the drawer hangs from: the coves flare out toward the
/// owner surface (bar or dock) on that edge, and the convex rounded
/// corners sit on the far edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoveSide {
    Top,
    Bottom,
    Left,
    Right,
}

/// A dock menu opens away from the dock's edge, so its coves face the
/// dock, not the bar; bar panels face the bar.
pub fn cove_side_for(placement: PanelPlacement, bar: crate::settings::BarPosition) -> CoveSide {
    match placement {
        PanelPlacement::At { dock, .. } => match dock {
            crate::settings::DockPosition::Bottom => CoveSide::Bottom,
            crate::settings::DockPosition::Top => CoveSide::Top,
            crate::settings::DockPosition::Left => CoveSide::Left,
            crate::settings::DockPosition::Right => CoveSide::Right,
        },
        PanelPlacement::Bar | PanelPlacement::Widget { .. } => match bar {
            crate::settings::BarPosition::Top => CoveSide::Top,
            crate::settings::BarPosition::Bottom => CoveSide::Bottom,
        },
    }
}

/// The silhouette cache: a panel's geometry is fixed per kind and the
/// path is pure string work keyed by numbers that rarely move. One
/// build per shape, not one per frame (the host wrapper renders every
/// frame the panel is open).
fn cached_drawer_silhouette(
    width: f32,
    height: f32,
    cove: f32,
    radius: f32,
    side: CoveSide,
) -> Arc<[u8]> {
    static CACHE: OnceLock<Mutex<HashMap<(u32, u32, u32, u32, u8), Arc<[u8]>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (
        width.to_bits(),
        height.to_bits(),
        cove.to_bits(),
        radius.to_bits(),
        // the side rides as its discriminant: CoveSide is not Hash
        match side {
            CoveSide::Top => 0,
            CoveSide::Bottom => 1,
            CoveSide::Left => 2,
            CoveSide::Right => 3,
        },
    );
    let mut cache = cache.lock().expect("drawer silhouette cache");
    cache
        .entry(key)
        .or_insert_with(|| drawer_silhouette(width, height, cove, radius, side))
        .clone()
}

/// One continuous drawer silhouette: concave coves flaring out toward
/// the owning surface on one side, straight sides, convex rounded
/// corners on the other. `CoveSide::Top` faces the coves up (a top
/// bar's panels open downward); a bottom owner faces them down so the
/// drawer opens upward, and vertical owners face them sideways.
pub fn drawer_silhouette(
    width: f32,
    height: f32,
    cove: f32,
    radius: f32,
    side: CoveSide,
) -> Arc<[u8]> {
    let body_left = cove;
    let body_right = width - cove;
    let path = match side {
        CoveSide::Top => {
            let body_bottom = height - radius;
            format!(
                "M 0 0 A {c} {c} 0 0 1 {c} {c} L {bl} {bb} A {r} {r} 0 0 0 {bl2} {h} L {br2} {h} A {r} {r} 0 0 0 {br} {bb} L {br} {c} A {c} {c} 0 0 1 {w} 0 Z",
                c = cove,
                bl = body_left,
                bl2 = body_left + radius,
                bb = body_bottom,
                br2 = body_right - radius,
                br = body_right,
                r = radius,
                h = height,
                w = width,
            )
        }
        CoveSide::Bottom => {
            // the mirror of the top-hung path: y runs the other way, so
            // every arc's sweep flag flips too
            let body_top = radius;
            format!(
                "M 0 {h} A {c} {c} 0 0 0 {c} {c2} L {bl} {r2} A {r} {r} 0 0 1 {bl2} 0 L {br2} 0 A {r} {r} 0 0 1 {br} {r2} L {br} {c2} A {c} {c} 0 0 0 {w} {h} Z",
                c = cove,
                c2 = height - cove,
                bl = body_left,
                bl2 = body_left + radius,
                br2 = body_right - radius,
                br = body_right,
                r = radius,
                r2 = body_top,
                h = height,
                w = width,
            )
        }
        CoveSide::Left => {
            // a vertical attachment: the left edge hangs flat, the
            // body's height is inset by the cove, rounded corners on
            // the right end. The traversal runs clockwise, so the
            // coves take sweep 0 and the convex corners sweep 1.
            format!(
                "M 0 0 A {c} {c} 0 0 0 {c} {c} L {tr} {c} A {r} {r} 0 0 1 {w} {c2} L {w} {br} A {r} {r} 0 0 1 {tr} {c3} L {c} {c3} A {c} {c} 0 0 0 0 {h} Z",
                c = cove,
                c2 = cove + radius,
                c3 = height - cove,
                br = height - cove - radius,
                tr = width - radius,
                r = radius,
                w = width,
                h = height,
            )
        }
        CoveSide::Right => {
            // the mirror of the left-hung path: x runs the other way,
            // so every arc's sweep flag flips too
            format!(
                "M {w} 0 A {c} {c} 0 0 1 {c2} {c} L {r2} {c} A {r} {r} 0 0 0 0 {c3} L 0 {br} A {r} {r} 0 0 0 {r2} {c4} L {c2} {c4} A {c} {c} 0 0 1 {w} {h} Z",
                c = cove,
                c2 = width - cove,
                c3 = cove + radius,
                c4 = height - cove,
                br = height - cove - radius,
                r = radius,
                r2 = radius,
                w = width,
                h = height,
            )
        }
    };
    format!(
        r#"<svg viewBox="0 0 {w} {h}" xmlns="http://www.w3.org/2000/svg"><path d="{path}" fill="currentColor"/></svg>"#,
        w = width,
        h = height,
    )
    .into_bytes()
    .into()
}

/// Where the next panel opens. The bar centers panels on its content; a
/// widget's mini panel hangs under the bar at the widget; a dock cell's
/// menu hangs beside the dock at the cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PanelPlacement {
    /// Under the bar, centered on the bar content.
    Bar,
    /// Under the bar, centered at x: a widget's mini panel.
    Widget { x: f32 },
    /// Beside the dock: x/y are the pointer in dock-window coordinates
    /// (screen coordinates along the dock's long axis), `offset` is the
    /// distance from the dock's edge (strip + gap).
    At {
        x: f32,
        y: f32,
        dock: crate::settings::DockPosition,
        offset: f32,
        /// Where the dock starts along its edge, and its length.
        span: (f32, f32),
    },
}

/// The geometry a panel view receives from the host; views never re-derive it.
/// `height` is the live surface height: panels wrapped in [`MeasureHeight`]
/// report their intrinsic height and the view refines this value (see
/// `CalendarView`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelGeometry {
    pub width: f32,
    pub height: f32,
    pub cove: f32,
}

/// Measures its child's laid-out height and reports it every frame at
/// prepaint. The alternative to hardcoded panel heights: the view's
/// `on_measure` decides what the number means (typically: refine the stored
/// `PanelGeometry.height` and resize the layer surface). Convergence is the
/// view's job: fire only on a real delta.
pub struct MeasureHeight {
    child: AnyElement,
    on_measure: std::sync::Arc<dyn Fn(f32, &mut Window, &mut App) + 'static>,
}

impl MeasureHeight {
    pub fn new(
        child: impl IntoElement,
        on_measure: impl Fn(f32, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            child: child.into_any_element(),
            on_measure: std::sync::Arc::new(on_measure),
        }
    }
}

impl Element for MeasureHeight {
    type RequestLayoutState = LayoutId; // the child's
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        // pass-through layout node: the child is the only contribution
        let child_layout_id = self.child.request_layout(window, cx);
        let layout_id = window.request_layout(Style::default(), [child_layout_id], cx);
        (layout_id, child_layout_id)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        child_layout_id: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let child_height = f32::from(window.layout_bounds(*child_layout_id).size.height);
        // The measured height applies after this frame completes, not
        // during prepaint: a view update that notifies mid-frame was
        // losing the drawer silhouette's sprite upload, so freshly
        // opened measured panels (the tray menu's transparent rows
        // made it obvious) rendered with no card at all until a
        // later repaint happened to refill the atlas.
        let handle = window.window_handle();
        let on_measure = self.on_measure.clone();
        cx.spawn(async move |cx| {
            handle
                .update(cx, |_, window, cx| (on_measure)(child_height, window, cx))
                .ok();
        })
        .detach();
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// The Bar's live content rect and edge, reported by the bar view into
/// the host. Panels center on the content's center line and sit flush
/// against the bar's inner face (`bar_edge`), measured from the edge
/// the bar hangs from; `position` says which edge that is and which
/// way the drawer faces.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct BarGeometry {
    pub content_x: f32,
    pub content_width: f32,
    pub bar_edge: f32,
    pub position: crate::settings::BarPosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKind {
    Settings,
    QuickSettings,
    Launcher,
    Calendar,
    Notifications,
    Volume,
    Brightness,
    Mic,
    PowerProfile,
    Media,
    System,
    Cpu,
    Ram,
    Temp,
    Disk,
    Battery,
    DockMenu,
    TrayMenu,
    Nostr,
    Weather,
    Wifi,
    Bluetooth,
    Updates,
    WorkspaceName,
}

impl PanelKind {
    /// The single table of panel dimensions and keyboard modes.
    fn geometry(self) -> (f32, f32, KeyboardInteractivity) {
        match self {
            PanelKind::Settings => (752., 672., KeyboardInteractivity::OnDemand),
            // 392 between the curves; measured height refines this
            PanelKind::QuickSettings => (424., 480., KeyboardInteractivity::OnDemand),
            PanelKind::Launcher => (560., 640., KeyboardInteractivity::Exclusive),
            // measured height refines this
            PanelKind::Calendar => (400., 455., KeyboardInteractivity::OnDemand),
            PanelKind::Notifications => (560., 520., KeyboardInteractivity::OnDemand),
            PanelKind::Volume => (360., 150., KeyboardInteractivity::OnDemand),
            PanelKind::Brightness => (360., 150., KeyboardInteractivity::OnDemand),
            PanelKind::Mic => (360., 150., KeyboardInteractivity::OnDemand),
            PanelKind::PowerProfile => (280., 182., KeyboardInteractivity::OnDemand),
            // measured height refines this: the player list sets it
            PanelKind::Media => (392., 274., KeyboardInteractivity::OnDemand),
            // measured height refines this
            PanelKind::System => (392., 440., KeyboardInteractivity::OnDemand),
            PanelKind::Cpu => (320., 220., KeyboardInteractivity::OnDemand),
            PanelKind::Ram | PanelKind::Temp | PanelKind::Disk => {
                (320., 220., KeyboardInteractivity::OnDemand)
            }
            PanelKind::Battery => (320., 220., KeyboardInteractivity::OnDemand),
            PanelKind::DockMenu => (180., 102., KeyboardInteractivity::OnDemand),
            // the tray menu's height is measured content: the bound is
            // the scroll cap for a long menu
            PanelKind::TrayMenu => (280., 480., KeyboardInteractivity::OnDemand),
            PanelKind::Nostr => (560., 520., KeyboardInteractivity::OnDemand),
            // measured height refines this: the forecast strip sets it
            PanelKind::Weather => (424., 240., KeyboardInteractivity::OnDemand),
            PanelKind::Wifi => (360., 320., KeyboardInteractivity::OnDemand),
            PanelKind::Bluetooth => (360., 320., KeyboardInteractivity::OnDemand),
            PanelKind::Updates => (560., 520., KeyboardInteractivity::OnDemand),
            // measured height refines this; it takes typing at once
            PanelKind::WorkspaceName => (320., 200., KeyboardInteractivity::Exclusive),
        }
    }

    pub fn namespace(self) -> &'static str {
        match self {
            PanelKind::Settings => "settings",
            PanelKind::QuickSettings => "quick-settings",
            PanelKind::Launcher => "launcher",
            PanelKind::Calendar => "calendar",
            PanelKind::Notifications => "notifications",
            PanelKind::Volume => "volume",
            PanelKind::Brightness => "brightness",
            PanelKind::Mic => "mic",
            PanelKind::PowerProfile => "power-profile",
            PanelKind::Media => "media",
            PanelKind::System => "system",
            PanelKind::Cpu => "cpu",
            PanelKind::Ram => "ram",
            PanelKind::Temp => "temp",
            PanelKind::Disk => "disk",
            PanelKind::Battery => "battery",
            PanelKind::DockMenu => "dock-menu",
            PanelKind::TrayMenu => "tray-menu",
            PanelKind::Nostr => "nostr",
            PanelKind::Weather => "weather",
            PanelKind::Wifi => "wifi",
            PanelKind::Bluetooth => "bluetooth",
            PanelKind::Updates => "updates",
            PanelKind::WorkspaceName => "workspace-name",
        }
    }

    /// The row of the panel table the compiler can't check for us: building
    /// the view. `geometry()` and `namespace()` cover the rest of the row.
    fn open_view(
        self,
        settings: gpui::Entity<crate::settings::Settings>,
        sysmon: gpui::Entity<crate::sysmon::SysMon>,
        notifications: gpui::Entity<crate::notifications::NotificationState>,
        nostr: gpui::Entity<crate::nostr::NostrState>,
        weather: gpui::Entity<crate::weather::WeatherState>,
        widgets: gpui::Entity<crate::widgets::CustomWidgets>,
        updates: gpui::Entity<crate::updates::UpdatesState>,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::AnyView {
        let (width, height, _) = self.geometry();
        let geometry = PanelGeometry {
            width,
            height,
            cove: COVE,
        };
        match self {
            PanelKind::Settings => cx
                .new(|cx| {
                    crate::settings_view::SettingsView::new(settings, widgets, window, cx, geometry)
                })
                .into(),
            PanelKind::QuickSettings => cx
                .new(|cx| {
                    crate::quick_panel::QuickPanelView::new(
                        settings,
                        sysmon,
                        notifications,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::Launcher => cx
                .new(|cx| crate::launcher::LauncherView::new(settings, window, cx, geometry))
                .into(),
            PanelKind::Calendar => cx
                .new(|cx| crate::calendar::CalendarView::new(settings, cx, geometry))
                .into(),
            PanelKind::Notifications => cx
                .new(|cx| {
                    crate::notifications_view::NotificationsView::new(
                        notifications,
                        settings,
                        window,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::Volume => cx
                .new(|cx| {
                    crate::slider_panel::SliderPanelView::new(
                        crate::slider_panel::SliderKind::Volume,
                        sysmon,
                        window,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::Brightness => cx
                .new(|cx| {
                    crate::slider_panel::SliderPanelView::new(
                        crate::slider_panel::SliderKind::Brightness,
                        sysmon,
                        window,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::Mic => cx
                .new(|cx| {
                    crate::slider_panel::SliderPanelView::new(
                        crate::slider_panel::SliderKind::Mic,
                        sysmon,
                        window,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::PowerProfile => cx
                .new(|cx| crate::power_panel::PowerProfileView::new(sysmon, window, cx, geometry))
                .into(),
            PanelKind::Media => cx
                .new(|cx| crate::media_panel::MediaPanelView::new(sysmon, window, cx, geometry))
                .into(),
            PanelKind::System => cx
                .new(|cx| crate::system_panel::SystemPanelView::new(sysmon, cx, geometry))
                .into(),
            PanelKind::Cpu => cx
                .new(|cx| {
                    crate::sysinfo_panel::SysPanelView::new(
                        crate::sysinfo_panel::SysPanel::Cpu,
                        sysmon,
                        window,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::Ram => cx
                .new(|cx| {
                    crate::sysinfo_panel::SysPanelView::new(
                        crate::sysinfo_panel::SysPanel::Ram,
                        sysmon,
                        window,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::Temp => cx
                .new(|cx| {
                    crate::sysinfo_panel::SysPanelView::new(
                        crate::sysinfo_panel::SysPanel::Temp,
                        sysmon,
                        window,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::Disk => cx
                .new(|cx| {
                    crate::sysinfo_panel::SysPanelView::new(
                        crate::sysinfo_panel::SysPanel::Disk,
                        sysmon,
                        window,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::Battery => cx
                .new(|cx| {
                    crate::sysinfo_panel::SysPanelView::new(
                        crate::sysinfo_panel::SysPanel::Battery,
                        sysmon,
                        window,
                        cx,
                        geometry,
                    )
                })
                .into(),
            PanelKind::DockMenu => {
                let context = cx.global::<PanelHost>().dock_menu();
                let session = cx.global::<PanelHost>().niri.clone();
                cx.new(|cx| {
                    crate::dock::DockMenuView::new(context, settings, session, cx, geometry)
                })
                .into()
            }
            PanelKind::WorkspaceName => {
                let target = cx.global::<PanelHost>().workspace_name.clone();
                let session = cx.global::<PanelHost>().niri.clone();
                cx.new(|cx| {
                    crate::workspace_name::WorkspaceNameView::new(
                        target, settings, session, window, cx, geometry,
                    )
                })
                .into()
            }
            PanelKind::TrayMenu => {
                let tray = cx.global::<PanelHost>().tray.clone();
                cx.new(|cx| crate::tray_menu::TrayMenuView::new(tray, window, cx, geometry))
                    .into()
            }
            PanelKind::Nostr => cx
                .new(|cx| crate::nostr_panel::NostrSignerView::new(nostr, window, cx, geometry))
                .into(),
            PanelKind::Weather => cx
                .new(|cx| {
                    crate::weather_panel::WeatherPanelView::new(
                        weather, settings, window, cx, geometry,
                    )
                })
                .into(),
            PanelKind::Wifi => cx
                .new(|cx| crate::wifi_panel::WifiPanelView::new(sysmon, window, cx, geometry))
                .into(),
            PanelKind::Bluetooth => cx
                .new(|cx| {
                    crate::bluetooth_panel::BluetoothPanelView::new(sysmon, window, cx, geometry)
                })
                .into(),
            PanelKind::Updates => cx
                .new(|cx| {
                    crate::updates_panel::UpdatesPanelView::new(updates, window, cx, geometry)
                })
                .into(),
        }
    }
}

/// The seam every panel consumer talks to. Lives as a gpui Global so views in
/// any window (scrim clicks, escape keys, the bar's buttons) reach the same host.
/// Borrowing rule: the global is only held in short blocks, never across a
/// call that also needs `cx`.
pub struct PanelHost {
    settings: gpui::Entity<crate::settings::Settings>,
    sysmon: gpui::Entity<crate::sysmon::SysMon>,
    notifications: gpui::Entity<crate::notifications::NotificationState>,
    /// The signer's shared snapshot: the Nostr panel's state, and the
    /// bar widget's.
    nostr: gpui::Entity<crate::nostr::NostrState>,
    /// The weather's slow snapshot: the panel's state and the bar
    /// widget's.
    weather: gpui::Entity<crate::weather::WeatherState>,
    /// The user-made widgets' runner: the settings page's custom
    /// section reads its discovery snapshot.
    widgets: gpui::Entity<crate::widgets::CustomWidgets>,
    /// The system updates' slow snapshot: the panel's state and the
    /// chip's.
    updates: gpui::Entity<crate::updates::UpdatesState>,
    /// The bar view, told about panel transitions so it can suppress the
    /// tooltips the compositor's re-entry would otherwise resurrect: the
    /// views keyed by their output, since the transition's synthesized
    /// pointer move only lands on the target output's bar.
    bar_views: HashMap<String, gpui::WeakEntity<crate::bar::ShellBar>>,
    /// The session mirror: what "the focused output" means when a toggle
    /// names no output (the msg verbs), and the toasts' anchor choice.
    niri: gpui::Entity<crate::session::SessionState>,
    /// Live bar geometry per output, reported by each bar view.
    bars: HashMap<String, BarGeometry>,
    /// The output the open panel targets: chosen by the click (the
    /// toggling bar's own output) or the focused output (msg verbs),
    /// and the panel surface is created display-targeted to it.
    target: Option<String>,
    open: Option<OpenPanel>,
    /// Where the next open panel hangs, set by the toggle flavors.
    placement: PanelPlacement,
    /// The context menu target a dock cell right-clicked: consumed by the
    /// `DockMenuView` construction.
    dock_menu: Option<crate::dock::DockMenuContext>,
    /// The workspace the naming card names.
    workspace_name: Option<crate::workspace_name::NameTarget>,
    /// Each bar's workspace buttons, by output: where they are along the
    /// bar, and the workspace. The scrim covers the bar while a panel
    /// is open, so a right-click there finds the button through this.
    workspace_spots: HashMap<String, Vec<(f32, f32, crate::workspace_name::NameTarget)>>,
    /// The tray's state: the tray menu's panel reads the open menu's
    /// tree from it.
    tray: Option<gpui::Entity<crate::tray::TrayState>>,
}

struct OpenPanel {
    kind: PanelKind,
    /// The session's windows, kept for liveness probes: a session whose
    /// surfaces the compositor closed (its output went away) reads as
    /// closed, so the next toggle opens instead of eating the press.
    windows: Vec<gpui::AnyWindowHandle>,
    close: Box<dyn Fn(&mut App)>,
}

/// The one view `open_window` sees, whichever concrete view the panel table
/// built: renders the wrapped view.
struct PanelView(gpui::AnyView);

impl Render for PanelView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.0.clone()
    }
}

impl Global for PanelHost {}

impl PanelHost {
    /// The session mirror the panels read.
    pub fn session(&self) -> gpui::Entity<crate::session::SessionState> {
        self.niri.clone()
    }
}

impl PanelHost {
    pub fn new(
        niri: gpui::Entity<crate::session::SessionState>,
        settings: gpui::Entity<crate::settings::Settings>,
        sysmon: gpui::Entity<crate::sysmon::SysMon>,
        notifications: gpui::Entity<crate::notifications::NotificationState>,
        nostr: gpui::Entity<crate::nostr::NostrState>,
        weather: gpui::Entity<crate::weather::WeatherState>,
        widgets: gpui::Entity<crate::widgets::CustomWidgets>,
        updates: gpui::Entity<crate::updates::UpdatesState>,
    ) -> Self {
        Self {
            settings,
            sysmon,
            notifications,
            nostr,
            weather,
            widgets,
            updates,
            niri,
            bar_views: HashMap::new(),
            bars: HashMap::new(),
            target: None,
            open: None,
            placement: PanelPlacement::Bar,
            dock_menu: None,
            workspace_name: None,
            workspace_spots: HashMap::new(),
            tray: None,
        }
    }

    /// The bar reports its identity at construction (it reports geometry
    /// later, at render): `output` is the compositor's output name the
    /// bar's surface was created for, the map key every per-output
    /// lookup here speaks.
    pub fn set_bar(&mut self, output: String, bar: gpui::WeakEntity<crate::bar::ShellBar>) {
        self.bar_views.insert(output, bar);
    }

    /// The bar reports its content rect whenever it changes; panels center
    /// against it.
    pub fn report_bar_geometry(&mut self, output: &str, bar: BarGeometry) {
        self.bars.insert(output.to_owned(), bar);
    }

    /// The bar geometry the open panel's chrome places against:
    /// `target`'s when it reported one, else any bar's (a msg verb
    /// before the focused output's bar ever rendered), else the
    /// default (a session with no bar yet).
    pub fn bar(&self) -> BarGeometry {
        self.target
            .as_ref()
            .and_then(|output| self.bars.get(output))
            .or_else(|| self.bars.values().next())
            .copied()
            .unwrap_or_default()
    }

    /// The bar geometry a toast anchors to: the focused output's bar,
    /// else any reported bar (the mirror has no focus yet), else the
    /// default. Toasts follow focus, not the last toggle.
    pub fn toast_bar(&self, cx: &App) -> BarGeometry {
        let focused = self
            .niri
            .read(cx)
            .focused_output()
            .and_then(|output| self.bars.get(output))
            .or_else(|| self.bars.values().next())
            .copied();
        focused.unwrap_or_default()
    }

    /// The dock right-click target: read by the dock menu's construction.
    pub fn set_workspace_name(&mut self, target: Option<crate::workspace_name::NameTarget>) {
        self.workspace_name = target;
    }

    /// A bar is drawing again: its workspace buttons are placed anew,
    /// so a bar without them leaves none behind.
    pub fn clear_workspace_spots(&mut self, output: &str) {
        if let Some(spots) = self.workspace_spots.get_mut(output) {
            spots.clear();
        }
    }

    /// Where a bar's workspace button is, as painted.
    pub fn place_workspace(
        &mut self,
        output: &str,
        left: f32,
        right: f32,
        target: crate::workspace_name::NameTarget,
    ) {
        self.workspace_spots
            .entry(output.to_string())
            .or_default()
            .push((left, right, target));
    }

    /// The workspace button at a point on an output's screen, if the
    /// point is on its bar.
    fn workspace_at(
        &self,
        output: &str,
        x: f32,
        y: f32,
        viewport_h: f32,
    ) -> Option<crate::workspace_name::NameTarget> {
        spot_at(
            self.workspace_spots.get(output)?,
            *self.bars.get(output)?,
            (x, y),
            viewport_h,
        )
    }

    pub fn set_dock_menu(&mut self, context: Option<crate::dock::DockMenuContext>) {
        self.dock_menu = context;
    }

    pub fn dock_menu(&self) -> Option<crate::dock::DockMenuContext> {
        self.dock_menu.clone()
    }

    /// The tray's state, handed over at startup: the tray menu's panel
    /// construction reads it.
    pub fn set_tray(&mut self, tray: Option<gpui::Entity<crate::tray::TrayState>>) {
        self.tray = tray;
    }

    fn take_close(&mut self) -> Option<Box<dyn Fn(&mut App)>> {
        self.open.take().map(|session| session.close)
    }
}

/// Whether a panel of this kind is open with its surfaces actually
/// alive: a session whose windows the compositor closed (its output
/// went away) reads as closed. Free function because the probe needs
/// `cx`; the plain kind check alone would leave a stale session
/// reporting itself open forever.
pub fn is_open(kind: &PanelKind, cx: &mut App) -> bool {
    let Some(windows) = cx
        .global::<PanelHost>()
        .open
        .as_ref()
        .filter(|session| session.kind == *kind)
        .map(|session| session.windows.clone())
    else {
        return false;
    };
    windows
        .iter()
        .any(|window| window.update(cx, |_, _, _| {}).is_ok())
}

/// Toggle a panel open/closed on the focused output's bar: the msg
/// verbs' flavor (and anything that cannot name an output). Falls back
/// to any bar when the focused output has none yet.
pub fn toggle_panel(kind: PanelKind, cx: &mut App) {
    let target = {
        let host = cx.global::<PanelHost>();
        host.niri
            .read(cx)
            .focused_output()
            .map(str::to_owned)
            .filter(|output| host.bars.contains_key(output))
            .or_else(|| host.bars.keys().next().cloned())
    };
    cx.global_mut::<PanelHost>().placement = PanelPlacement::Bar;
    open_panel(kind, target, cx);
}

/// The clock setting, for the panels that do not hold the settings.
pub fn twelve_hour(cx: &App) -> bool {
    cx.global::<PanelHost>().settings.read(cx).clock.twelve_hour
}

/// Swaps the open panel for another on the same output.
pub fn switch_panel(kind: PanelKind, cx: &mut App) {
    let target = {
        let host = cx.global_mut::<PanelHost>();
        host.placement = PanelPlacement::Bar;
        host.target.clone()
    };
    open_panel(kind, target, cx);
}

/// Toggle a panel open/closed on one output's bar, centered on its
/// content: the bar fixture clicks' flavor.
pub fn toggle_panel_on(output: &str, kind: PanelKind, cx: &mut App) {
    cx.global_mut::<PanelHost>().placement = PanelPlacement::Bar;
    open_panel(kind, Some(output.to_owned()), cx);
}

/// Toggle a panel open/closed, hanging it centered under `anchor_x` (the
/// pointer x at widget-click time, in that bar's own coordinates)
/// instead of centered on the bar content.
pub fn toggle_panel_anchored_on(output: &str, kind: PanelKind, anchor_x: f32, cx: &mut App) {
    cx.global_mut::<PanelHost>().placement = PanelPlacement::Widget { x: anchor_x };
    open_panel(kind, Some(output.to_owned()), cx);
}

/// Toggle a panel open/closed beside the dock at the pointer: the dock's
/// context menu placement. `offset` is the distance from the dock's edge
/// to its outer face (its strip). The menu opens on the dock's own output.
pub fn toggle_panel_at(
    output: &str,
    kind: PanelKind,
    x: f32,
    y: f32,
    dock: crate::settings::DockPosition,
    offset: f32,
    span: (f32, f32),
    cx: &mut App,
) {
    cx.global_mut::<PanelHost>().placement = PanelPlacement::At {
        x,
        y,
        dock,
        offset,
        span,
    };
    open_panel(kind, Some(output.to_owned()), cx);
}

fn open_panel(kind: PanelKind, target: Option<String>, cx: &mut App) {
    // a panel would open over a window lock, where the launcher could
    // start an app with no password, or wait under a session lock. Every
    // way to open one comes through here
    if crate::surfaces::locked(cx) {
        log::info!("the session is locked: not opening {kind:?}");
        return;
    }
    // a session whose surfaces the compositor closed (its output went
    // away) reads as closed: running the stale close would only log
    // "window not found", and the toggle would eat its own press
    let open_windows = cx
        .global::<PanelHost>()
        .open
        .as_ref()
        .map(|session| session.windows.clone())
        .unwrap_or_default();
    let dead = !open_windows.is_empty()
        && open_windows
            .iter()
            .all(|window| window.update(cx, |_, _, _| {}).is_err());
    let closed = {
        let host = cx.global_mut::<PanelHost>();
        if dead {
            host.open = None;
            (None, None)
        } else {
            let closed_kind = host.open.as_ref().map(|session| session.kind);
            log::info!("toggle_panel({kind:?}): open={:?}", closed_kind);
            (closed_kind, host.take_close())
        }
    };
    panel_closed(closed.0, cx);
    if let (Some(closed_kind), Some(close)) = closed {
        defer_close(close, cx);
        if closed_kind == kind {
            return;
        }
    }

    let (settings, sysmon, notifications, nostr, weather, widgets, updates) = {
        let host = cx.global_mut::<PanelHost>();
        host.target = target.clone();
        (
            host.settings.clone(),
            host.sysmon.clone(),
            host.notifications.clone(),
            host.nostr.clone(),
            host.weather.clone(),
            host.widgets.clone(),
            host.updates.clone(),
        )
    };
    // the drawer's width and height are the view's business now (the
    // surface spans the output); only the keyboard mode shapes it
    let (_, _, keyboard) = kind.geometry();
    let namespace = kind.namespace();

    // the surface is display-targeted: the panel renders in the
    // target output's own coordinates, so its drawer lands under the
    // bar that toggled it. No matching display (the output vanished
    // between the click and here) falls back to the first display,
    // the no-bar behavior.
    let displays = cx.displays();
    let display_id = target
        .as_ref()
        .and_then(|output| {
            displays
                .iter()
                .find(|display| display_key(display) == *output)
        })
        .or_else(|| displays.first())
        .map(|display| display.id());

    let mut close_steps: Vec<Box<dyn Fn(&mut App)>> = Vec::new();
    let mut windows: Vec<gpui::AnyWindowHandle> = Vec::new();

    let scrim_output = target.clone();
    match cx.open_window_sync(scrim_options(display_id), |_, cx| {
        cx.new(|_| ScrimView {
            output: scrim_output,
        })
    }) {
        Ok(handle) => {
            windows.push(*handle);
            close_steps.push(Box::new(move |cx| {
                if let Err(err) = handle.update(cx, |_, window, _| window.remove_window()) {
                    log::error!("closing {namespace} scrim failed: {err:#}");
                }
            }));
        }
        Err(err) => log::error!("failed to open {namespace} scrim: {err:#}"),
    }

    let panel_close: Box<dyn Fn(&mut App)> = match cx.open_window_sync(
        panel_window_options(namespace, keyboard, display_id),
        |window, cx| {
            let view = kind.open_view(
                settings.clone(),
                sysmon.clone(),
                notifications.clone(),
                nostr.clone(),
                weather.clone(),
                widgets.clone(),
                updates.clone(),
                window,
                cx,
            );
            cx.new(|_| PanelView(view))
        },
    ) {
        Ok(handle) => {
            windows.push(*handle);
            Box::new(move |cx| {
                if let Err(err) = handle.update(cx, |_, window, _| window.remove_window()) {
                    log::error!("closing {namespace} panel failed: {err:#}");
                }
            })
        }
        Err(err) => {
            log::error!("failed to open {namespace} panel: {err:#}");
            Box::new(|_| {})
        }
    };
    close_steps.push(panel_close);

    {
        let host = cx.global_mut::<PanelHost>();
        host.open = Some(OpenPanel {
            kind,
            windows,
            close: Box::new(move |cx| {
                for close_step in &close_steps {
                    close_step(cx);
                }
            }),
        });
        log::info!("toggle_panel({kind:?}): opened");
    }
    notify_bar(cx);
}

/// Run a captured close sequence after the current dispatch completes:
/// closing a window from inside its own event dispatch fails: the dispatch
/// holds the window out of the app's window slab, so the re-entrant
/// `handle.update` reports "window not found" and the surface ghosts,
/// permanently eating clicks.
pub(crate) fn defer_close(close: Box<dyn Fn(&mut App)>, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(|cx| close(cx));
    })
    .detach();
}

/// Re-render open panel surfaces so their drawers re-anchor to freshly
/// reported bar geometry (a mode change, or a bar align/width change).
/// Deferred like `defer_close`: report_bar_geometry runs inside the
/// bar's own render dispatch, and refreshing another window re-entrantly
/// there would fail the same way.
pub(crate) fn refresh_open_panels(cx: &mut App) {
    let windows = cx
        .global::<PanelHost>()
        .open
        .as_ref()
        .map(|session| session.windows.clone());
    let Some(windows) = windows else {
        return;
    };
    cx.spawn(async move |cx| {
        cx.update(|cx| {
            for window in windows {
                // a panel closing mid-refresh is the expected race:
                // there is nothing left to re-anchor
                window.update(cx, |_, window, _| window.refresh()).ok();
            }
        });
    })
    .detach();
}

/// Dismiss whatever panel is open, if any.
pub fn close_panels(cx: &mut App) {
    let (closed_kind, close) = match cx.global_mut::<PanelHost>().open.take() {
        Some(session) => (Some(session.kind), Some(session.close)),
        None => (None, None),
    };
    log::info!(
        "close_panels: {}",
        if close.is_some() {
            "had a panel"
        } else {
            "nothing open"
        }
    );
    notify_bar(cx);
    panel_closed(closed_kind, cx);
    if let Some(close) = close {
        defer_close(close, cx);
    }
}

/// A panel's close bookkeeping beyond the surfaces: the tray menu's
/// session retires with its panel (every close path funnels here).
fn panel_closed(kind: Option<PanelKind>, cx: &mut App) {
    if kind == Some(PanelKind::TrayMenu)
        && let Some(tray) = cx.global::<PanelHost>().tray.clone()
    {
        tray.update(cx, |state, _| state.close_menu());
    }
}

/// Tell the bar a panel transition happened: it suppresses tooltips until
/// the pointer genuinely moves, because the compositor re-enters the bar
/// with a synthesized MouseMove (no real motion) once the scrim dies, and
/// that synthesized move resurrects whatever tooltip was last hovered.
///
/// Deferred via spawn: toggle_panel is often called from a bar click
/// listener, which runs inside the bar's own entity update; updating the
/// bar re-entrantly there would panic. The spawned task runs after the
/// current dispatch completes.
fn notify_bar(cx: &mut App) {
    let (target, views) = {
        let host = cx.global::<PanelHost>();
        (host.target.clone(), host.bar_views.clone())
    };
    // the synthesized move lands on the target output's bar only
    let view = target.as_ref().and_then(|output| views.get(output));
    if let Some(view) = view {
        let view = view.clone();
        cx.spawn(async move |cx| {
            if let Err(err) = view.update(cx, crate::bar::ShellBar::suppress_tooltips) {
                log::error!("notifying bar of a panel transition failed: {err:#}");
            }
        })
        .detach();
    }
}

/// Where the drawer sits in the panel surface. The surface spans the
/// whole output (surface coordinates are screen coordinates) and
/// carries no placement at all: this is computed at render from live
/// geometry, so mode, align, width, offset, and bar position changes
/// re-anchor an open panel without recreating anything. The client
/// never resizes the surface: a size on an all-edge-anchored surface
/// is the compositor's to assign, and niri kills surfaces that
/// set_size before their first configure.
fn drawer_origin(
    placement: PanelPlacement,
    bar: BarGeometry,
    viewport: Size<Pixels>,
    width: f32,
    height: f32,
) -> (f32, f32) {
    let viewport_w = f32::from(viewport.width);
    let viewport_h = f32::from(viewport.height);
    let on_screen_right = (viewport_w - width).max(0.);
    let on_screen_bottom = (viewport_h - height).max(0.);
    // a drawer hangs just off an inner face: `edge` away from the
    // screen edge its owner hugs, opening away from that owner
    let hang_below = |edge: f32| edge.min(on_screen_bottom);
    let hang_above = |edge: f32| (viewport_h - edge - height).max(0.).min(on_screen_bottom);
    let bar_y = match bar.position {
        crate::settings::BarPosition::Top => hang_below(bar.bar_edge),
        crate::settings::BarPosition::Bottom => hang_above(bar.bar_edge),
    };
    match placement {
        PanelPlacement::Bar => {
            let x = (bar.content_x + (bar.content_width - width) / 2.)
                .max(0.)
                .min(on_screen_right);
            (x, bar_y)
        }
        PanelPlacement::Widget { x } => {
            // under the widget, but never past either end of the bar:
            // a short bar keeps its panels under it
            let content_right = bar.content_x + bar.content_width;
            let x = (x - width / 2.)
                .min(content_right - width)
                .max(bar.content_x)
                .max(0.);
            (x, bar_y)
        }
        PanelPlacement::At {
            x, y, dock, offset, ..
        } => match dock {
            // horizontal dock: menu above/below it, centered on the cell
            crate::settings::DockPosition::Bottom => (
                (x - width / 2.).max(0.).min(on_screen_right),
                hang_above(offset),
            ),
            crate::settings::DockPosition::Top => (
                (x - width / 2.).max(0.).min(on_screen_right),
                hang_below(offset),
            ),
            // vertical dock: menu beside it, centered on the cell
            crate::settings::DockPosition::Left => {
                (offset, (y - height / 2.).max(0.).min(on_screen_bottom))
            }
            crate::settings::DockPosition::Right => (
                (viewport_w - offset - width).max(0.),
                (y - height / 2.).max(0.).min(on_screen_bottom),
            ),
        },
    }
}

/// A dock menu's placement in screen coordinates. The dock sits inside
/// the space the bar takes: past it on the same edge, and for a side
/// dock, starting below a top bar.
fn past_the_bar(placement: PanelPlacement, bar: BarGeometry) -> PanelPlacement {
    use crate::settings::{BarPosition, DockPosition};
    let PanelPlacement::At {
        x,
        mut y,
        dock,
        mut offset,
        mut span,
    } = placement
    else {
        return placement;
    };
    match (dock, bar.position) {
        (DockPosition::Top, BarPosition::Top) | (DockPosition::Bottom, BarPosition::Bottom) => {
            offset += bar.bar_edge;
        }
        (DockPosition::Left | DockPosition::Right, BarPosition::Top) => {
            y += bar.bar_edge;
            span.0 += bar.bar_edge;
        }
        _ => {}
    }
    PanelPlacement::At {
        x,
        y,
        dock,
        offset,
        span,
    }
}

/// Where a panel can join its bar or dock. A dock menu moves, if it has
/// to, so both coves meet the dock's straight edge. None when it is too
/// long for that, or wider than its bar (zero is a bar not drawn yet).
fn joined(
    placement: PanelPlacement,
    bar: BarGeometry,
    width: f32,
    height: f32,
) -> Option<PanelPlacement> {
    let PanelPlacement::At {
        mut x,
        mut y,
        dock,
        offset,
        span,
    } = placement
    else {
        let fits = bar.content_width <= 0. || width <= bar.content_width;
        return fits.then_some(placement);
    };
    let (center, length) = if dock.is_horizontal() {
        (&mut x, width)
    } else {
        (&mut y, height)
    };
    let first = span.0 + CORNER_RADIUS + length / 2.;
    let last = span.0 + span.1 - CORNER_RADIUS - length / 2.;
    if first > last {
        return None;
    }
    *center = center.clamp(first, last);
    Some(PanelPlacement::At {
        x,
        y,
        dock,
        offset,
        span,
    })
}

/// The body inside a drawer's rect: what is left between the coves,
/// which run along the attachment edge. Width and height in, the
/// body's inset from the rect's corner and its size out.
fn drawer_body(width: f32, height: f32, cove: f32, side: CoveSide) -> (f32, f32, f32, f32) {
    match side {
        CoveSide::Top | CoveSide::Bottom => (cove, 0., width - 2. * cove, height),
        CoveSide::Left | CoveSide::Right => (0., cove, width, height - 2. * cove),
    }
}

/// `drawer_origin` for a detached panel. The body with the gap around
/// it is placed like a drawer, which keeps the gap on every side; the
/// rect around the body comes back, so content lays out the same
/// attached or not.
fn detached_origin(
    placement: PanelPlacement,
    bar: BarGeometry,
    viewport: Size<Pixels>,
    geometry: PanelGeometry,
) -> (f32, f32) {
    let side = cove_side_for(placement, bar.position);
    let (inset_x, inset_y, body_w, body_h) =
        drawer_body(geometry.width, geometry.height, geometry.cove, side);
    let (x, y) = drawer_origin(
        placement,
        bar,
        viewport,
        body_w + 2. * DETACHED_GAP,
        body_h + 2. * DETACHED_GAP,
    );
    (x + DETACHED_GAP - inset_x, y + DETACHED_GAP - inset_y)
}

/// The panel's frame around content whose laid-out height sets the
/// panel's height: the measured-panel flow most panels share. `height`
/// picks the view's stored height, which the frame is drawn at; it
/// follows the content and redraws only on a real change (more than half
/// a pixel), so the measuring converges. The surface itself is never
/// resized: it spans the output, and the drawer reads this height at
/// render.
pub fn measured_chrome<V: 'static>(
    geometry: PanelGeometry,
    content: impl IntoElement,
    height: impl Fn(&mut V) -> &mut f32 + 'static,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let view = cx.weak_entity();
    let measured = MeasureHeight::new(content, move |measured, _, cx| {
        let _ = view.update(cx, |this, cx| {
            let stored = height(this);
            if (*stored - measured).abs() > 0.5 {
                *stored = measured;
                cx.notify();
            }
        });
    });
    chrome(geometry, window, cx, measured)
}

/// The host-owned wrapper every Panel wears (ADR-0004): paints the drawer
/// silhouette (or, detached, a rounded card over the body rect), maps the input region to the body rect (cove corners stay
/// click-through), insets the content by the cove, and dismisses on Esc.
/// Panel views render content only.
///
/// The drawer's full rect comes from `drawer_origin` at render time, so
/// the input region tracks it too.
pub fn chrome(
    geometry: PanelGeometry,
    window: &mut Window,
    cx: &mut App,
    content: impl IntoElement,
) -> Stateful<Div> {
    let PanelGeometry {
        width,
        height,
        cove,
    } = geometry;
    let (drawer_left, drawer_top, cove_side, attached) = {
        let host = cx.global::<PanelHost>();
        let bar = host.bar();
        let viewport = window.viewport_size();
        let placement = past_the_bar(host.placement, bar);
        let joined = joined(placement, bar, width, height)
            .filter(|_| host.settings.read(cx).bar.attach_panels);
        let (left, top) = match joined {
            Some(placement) => drawer_origin(placement, bar, viewport, width, height),
            None => detached_origin(placement, bar, viewport, geometry),
        };
        (
            left,
            top,
            cove_side_for(placement, bar.position),
            joined.is_some(),
        )
    };
    // map the input region to the body rect: the cove slivers at the
    // attachment edge stay click-through, so the exclusion runs along
    // the attachment edge's axis. The Wayland request is per-frame
    // work the compositor notices; only re-issue it when the rect
    // actually moves (per window: every panel open builds a new
    // surface, and a fresh window must make its own first request).
    let (inset_x, inset_y, body_w, body_h) = drawer_body(width, height, cove, cove_side);
    let body = Bounds {
        origin: point(px(drawer_left + inset_x), px(drawer_top + inset_y)),
        size: size(px(body_w), px(body_h)),
    };
    let region_key = (window.window_handle().window_id().as_u64(), body);
    {
        static LAST: Mutex<Option<(u64, Bounds<Pixels>)>> = Mutex::new(None);
        let mut last = LAST.lock().expect("panel input region key");
        if *last != Some(region_key) {
            window.set_input_region(Some(&[body]));
            *last = Some(region_key);
        }
    }
    let focus = crate::keys::panel_focus(window, cx);
    div()
        .id("panel-chrome")
        .track_focus(&focus)
        // only when nothing else has it: a click beside a text field
        // leaves the field its typing
        .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
            window.prevent_default()
        })
        .size_full()
        .relative()
        .on_key_down(|event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape" {
                close_panels(cx);
            } else if !is_open(&PanelKind::Launcher, cx) {
                // the launcher's arrows move through its results; a
                // text field or a slider stops the keys it uses first
                crate::keys::navigate(event, window, cx);
            }
        })
        .map(|el| {
            let color = rgba(crate::theme::current().panel_bg);
            if attached {
                el.child(
                    svg()
                        .data(&cached_drawer_silhouette(
                            width,
                            height,
                            cove,
                            CORNER_RADIUS,
                            cove_side,
                        ))
                        .absolute()
                        .top(px(drawer_top))
                        .left(px(drawer_left))
                        .w(px(width))
                        .h(px(height))
                        .text_color(color),
                )
            } else {
                el.child(
                    div()
                        .absolute()
                        .top(body.origin.y)
                        .left(body.origin.x)
                        .w(body.size.width)
                        .h(body.size.height)
                        .rounded(px(CORNER_RADIUS))
                        .bg(color),
                )
            }
        })
        .child(
            div()
                .absolute()
                .top(px(drawer_top))
                .left(px(drawer_left))
                .w(px(width))
                .h(px(height))
                // the coves run along the attachment edge
                .px(px(inset_x))
                .py(px(inset_y))
                .child(content),
        )
}

pub fn panel_window_options(
    namespace: &'static str,
    keyboard: KeyboardInteractivity,
    display_id: Option<DisplayId>,
) -> WindowOptions {
    // The surface spans the whole output, the scrim's shape, and
    // carries no placement at all: drawer_origin computes the drawer's
    // rect at render from live geometry, so any bar change re-anchors
    // an open panel without recreating anything. The client never
    // resizes the surface (a size on an all-edge-anchored surface is
    // the compositor's to assign, and niri kills set_size before the
    // first configure); the input region keeps clicks outside the
    // drawer passing through to the scrim.
    crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: namespace.to_string(),
        app_id: format!("kuma-shell-{namespace}"),
        keyboard,
        display_id,
        ..Default::default()
    })
}

pub fn scrim_options(display_id: Option<DisplayId>) -> WindowOptions {
    crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-shell-scrim".into(),
        app_id: "kuma-shell-scrim".into(),
        display_id,
        ..Default::default()
    })
}

/// The workspace button under a point, where the point is on the bar.
fn spot_at(
    spots: &[(f32, f32, crate::workspace_name::NameTarget)],
    bar: BarGeometry,
    (x, y): (f32, f32),
    viewport_h: f32,
) -> Option<crate::workspace_name::NameTarget> {
    let on_bar = match bar.position {
        crate::settings::BarPosition::Top => y <= bar.bar_edge,
        crate::settings::BarPosition::Bottom => y >= viewport_h - bar.bar_edge,
    };
    on_bar
        .then(|| {
            spots
                .iter()
                .find(|(left, right, _)| (*left..=*right).contains(&x))
        })
        .flatten()
        .map(|(_, _, target)| target.clone())
}

/// Fullscreen transparent surface below an open panel: any click on it
/// dismisses the panel. It covers the bar too, so a right-click on a
/// workspace there opens that workspace's naming card in the same step
/// (#165).
pub struct ScrimView {
    /// The output it covers.
    output: Option<String>,
}

impl Render for ScrimView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("scrim")
            .size_full()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| close_panels(cx))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    let viewport_h = f32::from(window.viewport_size().height);
                    let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
                    let host = cx.global::<PanelHost>();
                    let open = host.open.as_ref().map(|session| session.kind);
                    let named = host.workspace_name.as_ref().map(|target| target.id);
                    let spot = this
                        .output
                        .as_deref()
                        .and_then(|output| host.workspace_at(output, x, y, viewport_h));
                    close_panels(cx);
                    // the same workspace's card only closes
                    let Some(spot) = spot.filter(|spot| {
                        open != Some(PanelKind::WorkspaceName) || named != Some(spot.id)
                    }) else {
                        return;
                    };
                    if let Some(output) = this.output.clone()
                        && crate::session::can_name_workspaces()
                    {
                        cx.global_mut::<PanelHost>().set_workspace_name(Some(spot));
                        toggle_panel_anchored_on(&output, PanelKind::WorkspaceName, x, cx);
                    }
                }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::WindowKind;
    use gpui::layer_shell::{Anchor, Layer, LayerShellOptions};

    fn layer_of(options: &WindowOptions) -> &LayerShellOptions {
        match &options.kind {
            WindowKind::LayerShell(layer) => layer,
            _ => panic!("expected a layer-shell window"),
        }
    }

    fn origin(
        placement: PanelPlacement,
        bar: BarGeometry,
        viewport: (f32, f32),
        width: f32,
        height: f32,
    ) -> (f32, f32) {
        drawer_origin(
            placement,
            bar,
            size(px(viewport.0), px(viewport.1)),
            width,
            height,
        )
    }

    #[test]
    fn dock_menus_allow_for_the_bar() {
        use crate::settings::{BarPosition, DockPosition};
        let at = |dock| PanelPlacement::At {
            x: 500.,
            y: 300.,
            dock,
            offset: 64.,
            span: (200., 400.),
        };
        let moved = |dock, position| {
            let bar = BarGeometry {
                bar_edge: 40.,
                position,
                ..BarGeometry::default()
            };
            let PanelPlacement::At {
                y, offset, span, ..
            } = past_the_bar(at(dock), bar)
            else {
                unreachable!();
            };
            (y, offset, span.0)
        };
        assert_eq!(
            moved(DockPosition::Top, BarPosition::Top),
            (300., 104., 200.)
        );
        assert_eq!(
            moved(DockPosition::Bottom, BarPosition::Bottom),
            (300., 104., 200.)
        );
        assert_eq!(
            moved(DockPosition::Bottom, BarPosition::Top),
            (300., 64., 200.)
        );
        assert_eq!(
            moved(DockPosition::Left, BarPosition::Top),
            (340., 64., 240.)
        );
        assert_eq!(
            moved(DockPosition::Right, BarPosition::Bottom),
            (300., 64., 200.)
        );
    }

    #[test]
    fn a_dock_menu_joins_only_a_dock_it_fits() {
        use crate::settings::DockPosition;
        let join = |x, y, dock, length| {
            let at = PanelPlacement::At {
                x,
                y,
                dock,
                offset: 64.,
                span: (500., length),
            };
            joined(at, BarGeometry::default(), 212., 150.).map(|placement| match placement {
                PanelPlacement::At { x, y, .. } => (x, y),
                _ => unreachable!(),
            })
        };
        // in the middle it stays, and near an end it moves in
        assert_eq!(join(650., 9., DockPosition::Bottom, 300.), Some((650., 9.)));
        assert_eq!(join(510., 9., DockPosition::Top, 300.), Some((622., 9.)));
        assert_eq!(join(790., 9., DockPosition::Bottom, 300.), Some((678., 9.)));
        // 212 and two corners is the shortest dock it joins
        assert_eq!(join(600., 9., DockPosition::Bottom, 244.), Some((622., 9.)));
        assert_eq!(join(600., 9., DockPosition::Bottom, 243.), None);
        // a side dock goes by height
        assert_eq!(join(9., 510., DockPosition::Left, 200.), Some((9., 591.)));
        assert_eq!(join(9., 510., DockPosition::Right, 181.), None);
        // a bar's panel joins it unless it is the wider one
        let bar = BarGeometry {
            content_width: 640.,
            ..Default::default()
        };
        let on_bar = |width| joined(PanelPlacement::Bar, bar, width, 9e9);
        assert_eq!(on_bar(640.), Some(PanelPlacement::Bar));
        assert_eq!(on_bar(752.), None);
    }

    #[test]
    fn panel_surfaces_are_full_output_overlays() {
        // the surface carries no placement at all: all four edges, no
        // margins, and the client never resizes it (a size on an
        // all-edge-anchored surface is the compositor's to assign, and
        // niri kills set_size before the first configure)
        for placement in [
            PanelPlacement::Bar,
            PanelPlacement::Widget { x: 500. },
            PanelPlacement::At {
                x: 500.,
                y: 20.,
                dock: crate::settings::DockPosition::Bottom,
                offset: 72.,
                span: (0., 4000.),
            },
        ] {
            let _ = &placement;
            let options = panel_window_options("test", KeyboardInteractivity::OnDemand, None);
            let layer = layer_of(&options);
            assert_eq!(
                layer.anchor,
                Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT
            );
            assert_eq!(layer.margin, None);
            assert_eq!(layer.layer, Layer::Overlay);
            assert_eq!(layer.exclusive_zone, Some(px(-1.)));
        }
    }

    #[test]
    fn panel_hangs_flush_under_the_bar_centered_on_its_content() {
        // viewport 1000×800, content 600 centered → content_x 200; a
        // 400-wide panel centered on the content's center line is
        // screen-centered, hanging just under the bar's inner face.
        let bar = BarGeometry {
            content_x: 200.,
            content_width: 600.,
            bar_edge: 40.,
            ..Default::default()
        };
        assert_eq!(
            origin(PanelPlacement::Bar, bar, (1000., 800.), 400., 300.),
            (300., 40.)
        );
    }

    /// A detached panel's body: left, top, right, bottom.
    fn detached_body(placement: PanelPlacement, bar: BarGeometry) -> (f32, f32, f32, f32) {
        let geometry = PanelGeometry {
            width: 400.,
            height: 300.,
            cove: COVE,
        };
        let (x, y) = detached_origin(placement, bar, size(px(1280.), px(720.)), geometry);
        let side = cove_side_for(placement, bar.position);
        let (dx, dy, w, h) = drawer_body(400., 300., COVE, side);
        (x + dx, y + dy, x + dx + w, y + dy + h)
    }

    #[test]
    fn a_detached_panel_keeps_its_gap_from_the_bar_and_the_screen() {
        use crate::settings::BarPosition;
        let bar = |position| BarGeometry {
            content_x: 0.,
            content_width: 1280.,
            bar_edge: 36.,
            position,
        };
        // centered where the drawer would be, clear of the bar
        let (left, top, right, _) = detached_body(PanelPlacement::Bar, bar(BarPosition::Top));
        assert_eq!((left + right, top), (1280., 44.));
        let (_, _, _, bottom) = detached_body(PanelPlacement::Bar, bar(BarPosition::Bottom));
        assert_eq!(bottom, 720. - 44.);
        // a widget at either end of the bar
        let at = |x| detached_body(PanelPlacement::Widget { x }, bar(BarPosition::Top));
        assert_eq!(at(0.).0, 8.);
        assert_eq!(at(1280.).2, 1280. - 8.);
    }

    #[test]
    fn a_detached_dock_menu_keeps_its_gap_on_every_side_of_the_screen() {
        use crate::settings::DockPosition;
        let body = |dock, x, y| {
            let placement = PanelPlacement::At {
                x,
                y,
                dock,
                offset: 64.,
                span: (0., 4000.),
            };
            detached_body(placement, BarGeometry::default())
        };
        assert_eq!(body(DockPosition::Bottom, 640., 10.).3, 720. - 72.);
        assert_eq!(body(DockPosition::Top, 640., 10.).1, 72.);
        assert_eq!(body(DockPosition::Left, 10., 360.).0, 72.);
        assert_eq!(body(DockPosition::Right, 10., 360.).2, 1280. - 72.);
        // beside the first and last icons of a side dock
        assert_eq!(body(DockPosition::Left, 10., 0.).1, 8.);
        assert_eq!(body(DockPosition::Left, 10., 720.).3, 720. - 8.);
    }

    #[test]
    fn the_silhouette_faces_its_coves_toward_the_bar() {
        let top =
            String::from_utf8(drawer_silhouette(200., 100., 16., 12., CoveSide::Top).to_vec())
                .unwrap();
        let bottom =
            String::from_utf8(drawer_silhouette(200., 100., 16., 12., CoveSide::Bottom).to_vec())
                .unwrap();
        // top bar: concave coves at the top (toward the bar), convex
        // rounded corners at the bottom
        assert!(top.contains("M 0 0 A 16 16 0 0 1 16 16"), "{top}");
        assert!(top.contains("A 12 12 0 0 0 28 100"), "{top}");
        // bottom bar: mirrored, coves at the bottom, convex corners at
        // the top
        assert!(bottom.contains("M 0 100 A 16 16 0 0 0 16 84"), "{bottom}");
        assert!(bottom.contains("A 12 12 0 0 1 28 0"), "{bottom}");
    }

    #[test]
    fn the_silhouette_faces_its_coves_toward_a_vertical_dock() {
        let left =
            String::from_utf8(drawer_silhouette(200., 100., 16., 12., CoveSide::Left).to_vec())
                .unwrap();
        let right =
            String::from_utf8(drawer_silhouette(200., 100., 16., 12., CoveSide::Right).to_vec())
                .unwrap();
        // left dock: the left edge hangs flat toward the dock, coves
        // flare at its ends, rounded corners on the right end
        assert!(left.starts_with("<svg viewBox=\"0 0 200 100\""), "{left}");
        assert!(left.contains("M 0 0 A 16 16 0 0 0 16 16"), "{left}");
        assert!(left.contains("A 16 16 0 0 0 0 100"), "{left}");
        assert!(left.contains("A 12 12 0 0 1 200 28"), "{left}");
        // right dock: mirrored, coves at the right, rounded corners at
        // the left
        assert!(right.contains("M 200 0 A 16 16 0 0 1 184 16"), "{right}");
        assert!(right.contains("A 16 16 0 0 1 200 100"), "{right}");
        assert!(right.contains("A 12 12 0 0 0 0 28"), "{right}");
    }

    #[test]
    fn a_dock_menus_coves_face_the_dock_not_the_bar() {
        let at = |dock| PanelPlacement::At {
            x: 0.,
            y: 0.,
            dock,
            offset: 72.,
            span: (0., 4000.),
        };
        // a top bar: bar panels cove up, but a bottom dock's menu must
        // cove down toward the dock
        assert_eq!(
            cove_side_for(
                at(crate::settings::DockPosition::Bottom),
                crate::settings::BarPosition::Top
            ),
            CoveSide::Bottom
        );
        assert_eq!(
            cove_side_for(
                at(crate::settings::DockPosition::Top),
                crate::settings::BarPosition::Top
            ),
            CoveSide::Top
        );
        assert_eq!(
            cove_side_for(
                at(crate::settings::DockPosition::Left),
                crate::settings::BarPosition::Top
            ),
            CoveSide::Left
        );
        assert_eq!(
            cove_side_for(
                at(crate::settings::DockPosition::Right),
                crate::settings::BarPosition::Top
            ),
            CoveSide::Right
        );
        // bar and widget panels keep facing the bar either way
        assert_eq!(
            cove_side_for(PanelPlacement::Bar, crate::settings::BarPosition::Bottom),
            CoveSide::Bottom
        );
        assert_eq!(
            cove_side_for(
                PanelPlacement::Widget { x: 0. },
                crate::settings::BarPosition::Top
            ),
            CoveSide::Top
        );
    }

    #[test]
    fn panel_centers_on_the_bar_content_center_line() {
        // viewport 1000, content 600 centered → content_x 200; a panel
        // centered on the content's center line is screen-centered.
        let bar = BarGeometry {
            content_x: 200.,
            content_width: 600.,
            bar_edge: 40.,
            ..Default::default()
        };
        assert_eq!(
            origin(PanelPlacement::Bar, bar, (1000., 800.), 400., 300.),
            (300., 40.)
        );
    }

    #[test]
    fn panel_centers_on_content_even_when_content_is_narrower() {
        // content spans 800–1000 (center 900); panel centers on 900. The
        // viewport is wide enough that no edge clamp applies: a 400-wide
        // panel centered on 900 spans 700–1100.
        let bar = BarGeometry {
            content_x: 800.,
            content_width: 200.,
            bar_edge: 40.,
            ..Default::default()
        };
        assert_eq!(
            origin(PanelPlacement::Bar, bar, (1200., 800.), 400., 300.),
            (700., 40.)
        );
    }

    #[test]
    fn panel_left_edge_never_goes_negative() {
        let bar = BarGeometry {
            content_x: 0.,
            content_width: 200.,
            bar_edge: 0.,
            ..Default::default()
        };
        assert_eq!(
            origin(PanelPlacement::Bar, bar, (1000., 800.), 560., 300.),
            (0., 0.)
        );
    }

    #[test]
    fn bar_panel_clamps_to_the_screen_right_edge() {
        // content hugs the right edge (800–1000); a 560-wide drawer
        // centered on it would run 90px past the screen: clamp to the
        // viewport's right edge.
        let bar = BarGeometry {
            content_x: 800.,
            content_width: 200.,
            bar_edge: 40.,
            ..Default::default()
        };
        assert_eq!(
            origin(PanelPlacement::Bar, bar, (1000., 800.), 560., 300.),
            (440., 40.)
        );
    }

    #[test]
    fn unreported_bar_geometry_defaults_to_no_offset() {
        assert_eq!(
            origin(
                PanelPlacement::Bar,
                BarGeometry::default(),
                (0., 0.),
                560.,
                300.
            ),
            (0., 0.)
        );
    }

    #[test]
    fn anchored_panel_hangs_under_the_anchor() {
        let bar = BarGeometry {
            content_x: 200.,
            content_width: 600.,
            bar_edge: 40.,
            ..Default::default()
        };
        // widget at x=500; panel 360 wide centers under it
        assert_eq!(
            origin(
                PanelPlacement::Widget { x: 500. },
                bar,
                (1000., 800.),
                360.,
                150.
            ),
            (320., 40.)
        );
    }

    #[test]
    fn anchored_panel_clamps_to_screen_left_and_content_right() {
        let bar = BarGeometry {
            content_x: 0.,
            content_width: 600.,
            bar_edge: 40.,
            ..Default::default()
        };
        // anchor near the left edge: clamps to 0
        assert_eq!(
            origin(
                PanelPlacement::Widget { x: 50. },
                bar,
                (1000., 800.),
                360.,
                150.
            ),
            (0., 40.)
        );

        // anchor near the content's right edge: right edge clamps to 600
        assert_eq!(
            origin(
                PanelPlacement::Widget { x: 590. },
                bar,
                (1000., 800.),
                360.,
                150.
            ),
            (240., 40.)
        );
    }

    #[test]
    fn a_right_click_on_the_scrim_finds_the_workspace_under_it() {
        let target = |id| crate::workspace_name::NameTarget {
            id,
            idx: id as u8,
            name: None,
            output: None,
        };
        let spots = [(500., 520., target(1)), (520., 540., target(3))];
        let top = BarGeometry {
            bar_edge: 36.,
            ..Default::default()
        };
        let at = |x, y, bar| spot_at(&spots, bar, (x, y), 1200.).map(|spot| spot.id);
        assert_eq!(at(530., 15., top), Some(3));
        assert_eq!(at(505., 15., top), Some(1));
        // under the bar, or beside the buttons, is no workspace
        assert_eq!(at(530., 300., top), None);
        assert_eq!(at(700., 15., top), None);
        let bottom = BarGeometry {
            bar_edge: 36.,
            position: crate::settings::BarPosition::Bottom,
            ..Default::default()
        };
        assert_eq!(at(530., 1190., bottom), Some(3));
        assert_eq!(at(530., 15., bottom), None);
    }

    #[test]
    fn an_anchored_panel_stays_under_a_short_bar() {
        // a bar in the middle of the screen, 480 to 1440
        let bar = BarGeometry {
            content_x: 480.,
            content_width: 960.,
            bar_edge: 40.,
            ..Default::default()
        };
        let at = |x| {
            origin(
                PanelPlacement::Widget { x },
                bar,
                (1920., 1200.),
                320.,
                150.,
            )
            .0
        };
        // the first workspace, near the bar's left end
        assert_eq!(at(510.), 480.);
        // a tray icon near its right end
        assert_eq!(at(1420.), 1120.);
        // in the middle, centered on the widget
        assert_eq!(at(900.), 740.);
    }

    #[test]
    fn bottom_bar_panels_open_upward() {
        let bar = BarGeometry {
            content_x: 200.,
            content_width: 600.,
            bar_edge: 40.,
            position: crate::settings::BarPosition::Bottom,
        };
        // the drawer's bottom edge sits at the bar's inner face:
        // 460 + 300 + 40 = 800, the viewport's bottom
        assert_eq!(
            origin(PanelPlacement::Bar, bar, (1000., 800.), 400., 300.),
            (300., 460.)
        );
    }

    #[test]
    fn dock_menu_hangs_off_its_dock_edge() {
        // bottom dock: menu above it, centered on the clicked cell's x
        let placement = PanelPlacement::At {
            x: 500.,
            y: 20.,
            dock: crate::settings::DockPosition::Bottom,
            offset: 72.,
            span: (0., 4000.),
        };
        assert_eq!(
            origin(placement, BarGeometry::default(), (1000., 800.), 180., 96.),
            (410., 632.)
        );

        // top dock: menu below it
        let placement = PanelPlacement::At {
            x: 500.,
            y: 20.,
            dock: crate::settings::DockPosition::Top,
            offset: 72.,
            span: (0., 4000.),
        };
        assert_eq!(
            origin(placement, BarGeometry::default(), (1000., 800.), 180., 96.),
            (410., 72.)
        );

        // left dock: menu to the right of it, centered on the cell's y
        let placement = PanelPlacement::At {
            x: 20.,
            y: 600.,
            dock: crate::settings::DockPosition::Left,
            offset: 72.,
            span: (0., 4000.),
        };
        assert_eq!(
            origin(placement, BarGeometry::default(), (1000., 1080.), 180., 96.),
            (72., 552.)
        );

        // right dock: mirrored, menu's right edge at the dock's face
        let placement = PanelPlacement::At {
            x: 20.,
            y: 600.,
            dock: crate::settings::DockPosition::Right,
            offset: 72.,
            span: (0., 4000.),
        };
        assert_eq!(
            origin(placement, BarGeometry::default(), (1000., 1080.), 180., 96.),
            (748., 552.)
        );
    }

    #[test]
    fn dock_menu_clamps_to_the_screen_edge() {
        // bottom dock cell near the screen's right edge: the menu's
        // right edge clamps to the viewport
        let placement = PanelPlacement::At {
            x: 990.,
            y: 20.,
            dock: crate::settings::DockPosition::Bottom,
            offset: 72.,
            span: (0., 4000.),
        };
        assert_eq!(
            origin(placement, BarGeometry::default(), (1000., 800.), 180., 96.),
            (820., 632.)
        );

        // left dock cell near the screen's bottom: the menu's bottom
        // edge clamps to the viewport
        let placement = PanelPlacement::At {
            x: 20.,
            y: 1050.,
            dock: crate::settings::DockPosition::Left,
            offset: 72.,
            span: (0., 4000.),
        };
        assert_eq!(
            origin(placement, BarGeometry::default(), (1000., 1080.), 180., 96.),
            (72., 984.)
        );
    }

    #[test]
    fn every_panel_kind_has_a_complete_row() {
        for kind in [
            PanelKind::Settings,
            PanelKind::QuickSettings,
            PanelKind::System,
            PanelKind::Launcher,
            PanelKind::Calendar,
            PanelKind::Notifications,
            PanelKind::Volume,
            PanelKind::Brightness,
            PanelKind::Media,
            PanelKind::DockMenu,
            PanelKind::Nostr,
            PanelKind::Weather,
            PanelKind::Wifi,
        ] {
            let (width, height, keyboard) = kind.geometry();
            assert!(width > 0., "{kind:?} geometry");
            assert!(height > 0., "{kind:?} geometry");
            assert!(matches!(
                keyboard,
                KeyboardInteractivity::Exclusive | KeyboardInteractivity::OnDemand
            ));
            assert!(!kind.namespace().is_empty());
        }
        // namespaces are distinct: they key the layer surfaces
        assert_ne!(
            PanelKind::Settings.namespace(),
            PanelKind::Launcher.namespace()
        );
    }
}

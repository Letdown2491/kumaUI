//! The quick settings panel: the switches and sliders people reach for
//! most, with the Wi-Fi, Bluetooth and power pages opening in place.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, ClickEvent, Context, Div, Entity, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, Render, SharedString, Stateful, Task, Window, div, prelude::*, px, rgb, svg,
};
use kuma_platform::design;
use log::error;
use smol::channel::{Receiver, Sender};

use crate::keep_awake::{self, KeepAwake, Length};
use crate::keys::{Follow, KeyTarget as _};
use crate::audio_devices::{self, AudioDevice, Direction};
use crate::bluetooth_panel::BluetoothPanelView;
use crate::controls;
use crate::dnd_options::{DndOptions, hours_label, quiet_hours};
use crate::night_options::NightOptions;
use crate::notifications::NotificationState;
use crate::panel::{PanelGeometry, PanelKind};
use crate::panel_kit as kit;
use crate::settings::Settings;
use crate::sysmon::{Battery, BluetoothState, NetworkState, PROFILES, PowerProfile, SysMon};
use crate::wifi_panel::WifiPanelView;

/// The square buttons, the slider rows, and the profile choices.
const TARGET: f32 = 44.;
/// A device event often comes with others, and can come before
/// WirePlumber has settled. So wait a moment, then look again later.
const DEVICES_SETTLE: Duration = Duration::from_millis(250);
const DEVICES_AGAIN: Duration = Duration::from_secs(2);
/// In case an event was missed.
const DEVICES_CHECK: Duration = Duration::from_secs(30);
const TILE: f32 = 64.;
/// Narrow enough to leave "Do not disturb" its room.
const TILE_ARROW: f32 = 36.;

/// Whether the Wi-Fi list shows in the panel, for the scan's gate. It
/// means something only while the panel is open: each open resets it.
#[derive(Default)]
struct WifiListShown(bool);

impl gpui::Global for WifiListShown {}

pub fn wifi_list_shown(cx: &App) -> bool {
    cx.try_global::<WifiListShown>().is_some_and(|shown| shown.0)
}

#[derive(Clone)]
enum Page {
    Main,
    Wifi(Entity<WifiPanelView>),
    Bluetooth(Entity<BluetoothPanelView>),
    Dnd(Entity<DndOptions>),
    NightLight(Entity<NightOptions>),
    KeepAwake(Entity<KeepAwake>),
    Sound(Direction),
    Power,
}

#[derive(Clone, Copy, PartialEq)]
enum Slider {
    Volume,
    Brightness,
    Mic,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PowerAct {
    Lock,
    Suspend,
    LogOut,
    Restart,
    ShutDown,
}

impl PowerAct {
    fn label(self) -> &'static str {
        match self {
            PowerAct::Lock => "Lock",
            PowerAct::Suspend => "Suspend",
            PowerAct::LogOut => "Log out",
            PowerAct::Restart => "Restart",
            PowerAct::ShutDown => "Shut down",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            PowerAct::Lock => "icons/lock.svg",
            PowerAct::Suspend => "icons/moon.svg",
            PowerAct::LogOut => "icons/logout.svg",
            PowerAct::Restart => "icons/refresh.svg",
            PowerAct::ShutDown => "icons/power.svg",
        }
    }

    /// The ones that close every app ask first. Waking up undoes the
    /// others.
    fn asks(self) -> bool {
        !matches!(self, PowerAct::Lock | PowerAct::Suspend)
    }

    /// Do it, and wait for the answer.
    fn perform(self) -> anyhow::Result<()> {
        let (command, args) = match self {
            PowerAct::Lock => ("loginctl", ["lock-session"]),
            PowerAct::Suspend => ("systemctl", ["suspend"]),
            PowerAct::LogOut => return crate::session::log_out(),
            PowerAct::Restart => ("systemctl", ["reboot"]),
            PowerAct::ShutDown => ("systemctl", ["poweroff"]),
        };
        let output = std::process::Command::new(command).args(args).output()?;
        anyhow::ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    }

    fn run(self, cx: &mut App) {
        crate::panel::close_panels(cx);
        cx.background_spawn(async move {
            if let Err(err) = self.perform() {
                error!("{} failed: {err:#}", self.label());
            }
        })
        .detach();
    }
}

pub struct QuickPanelView {
    settings: Entity<Settings>,
    sysmon: Entity<SysMon>,
    notifications: Entity<NotificationState>,
    geometry: PanelGeometry,
    page: Page,
    /// The power action waiting for its answer.
    asking: Option<PowerAct>,
    dragging: Option<(Slider, controls::TrackStash)>,
    devices: Vec<AudioDevice>,
    follow: Follow,
    /// Choices still being made, and a count that moves as each starts
    /// and ends: a list read before or during one must not undo it on
    /// screen.
    choosing: usize,
    chosen: usize,
    /// Asks for the devices to be read again.
    look: Sender<()>,
    /// Reads the devices as they change, while the panel is open.
    _devices: Task<()>,
}

impl QuickPanelView {
    pub fn new(
        settings: Entity<Settings>,
        sysmon: Entity<SysMon>,
        notifications: Entity<NotificationState>,
        cx: &mut Context<Self>,
        geometry: PanelGeometry,
    ) -> Self {
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        cx.observe(&sysmon, |_, _, cx| cx.notify()).detach();
        cx.observe(&notifications, |_, _, cx| cx.notify()).detach();
        if let Some(awake) = keep_awake::shared(cx) {
            cx.observe(&awake, |_, _, cx| cx.notify()).detach();
        }
        cx.set_global(WifiListShown(false));
        // before the first read, so that no change is missed
        let (look, hints) = crate::audio_events::watch_devices();
        Self {
            settings,
            sysmon,
            notifications,
            geometry,
            page: Page::Main,
            asking: None,
            dragging: None,
            devices: Vec::new(),
            follow: Follow::default(),
            choosing: 0,
            chosen: 0,
            look,
            _devices: Self::watch_devices(hints, cx),
        }
    }

    fn watch_devices(hints: Receiver<()>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let mut hinted = false;
            while let Ok(chosen) = this.read_with(cx, |this, _| this.chosen) {
                let devices = cx.background_spawn(async { audio_devices::list() }).await;
                let Ok(used) = this.update(cx, |this, cx| match devices {
                    Ok(_) if this.choosing > 0 || chosen != this.chosen => false,
                    Ok(devices) => {
                        if devices != this.devices {
                            this.devices = devices;
                            cx.notify();
                        }
                        true
                    }
                    Err(err) => {
                        log::info!("listing audio devices failed: {err:#}");
                        false
                    }
                }) else {
                    break;
                };
                let wait = devices_wait(hinted, used, crate::audio_events::live());
                let timer = cx.background_executor().timer(wait);
                hinted = smol::future::or(async { hints.recv().await.is_ok() }, async {
                    timer.await;
                    false
                })
                .await;
                if hinted {
                    cx.background_executor().timer(DEVICES_SETTLE).await;
                    // this read answers any that came while waiting
                    let _ = hints.try_recv();
                }
            }
        })
    }

    fn choose_device(&mut self, id: u32, direction: Direction, cx: &mut Context<Self>) {
        self.choosing += 1;
        self.chosen += 1;
        for device in self.devices.iter_mut().filter(|device| device.direction == direction) {
            device.current = device.id == id;
        }
        cx.notify();
        let choose = audio_devices::choose(id, direction);
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { choose() }).await;
            if let Err(err) = result {
                error!("choosing an audio device failed: {err:#}");
                cx.update(|cx| crate::osd::say("That device couldn't be used", cx));
            }
            let _ = this.update(cx, |this, _| {
                this.choosing -= 1;
                this.chosen += 1;
                // reads during it were ignored, and it may have failed
                let _ = this.look.try_send(());
            });
        })
        .detach();
    }

    fn devices(&self, direction: Direction) -> impl Iterator<Item = &AudioDevice> {
        self.devices.iter().filter(move |device| device.direction == direction)
    }

    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        cx.set_global(WifiListShown(matches!(page, Page::Wifi(_))));
        self.page = page;
        self.asking = None;
        self.dragging = None;
        cx.notify();
    }

    /// What a page's Back button does.
    fn back(cx: &mut Context<Self>) -> kit::OnBack {
        let view = cx.weak_entity();
        Rc::new(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |this, cx| this.go(Page::Main, cx));
        })
    }

    fn slide(&self, which: Slider, percent: u8, cx: &mut Context<Self>) {
        self.sysmon.update(cx, |sysmon, cx| match which {
            Slider::Volume => sysmon.request_set_volume(percent, cx),
            Slider::Brightness => sysmon.request_set_brightness(percent, cx),
            Slider::Mic => sysmon.request_set_mic_volume(percent, cx),
        });
    }

    /// One slider. Only the track slides, so the icon is free to mute.
    fn slider(
        &self,
        which: Slider,
        percent: u8,
        muted: Option<bool>,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = crate::theme::current();
        let (icon, name) = match which {
            Slider::Volume => ("icons/volume.svg", "sound"),
            Slider::Brightness => ("icons/brightness.svg", "brightness"),
            Slider::Mic => ("icons/mic.svg", "microphone"),
        };
        let is_muted = muted == Some(true);
        let glyph = svg()
            .path(icon)
            .size(px(18.))
            .flex_none()
            .text_color(rgb(if is_muted { crate::theme::URGENT } else { theme.text }));
        let square = div()
            .id(SharedString::from(format!("quick-{name}")))
            .size(px(TARGET))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(design::RADIUS_CONTROL))
            .child(glyph);
        let square = if muted.is_some() {
            let verb = if is_muted { "Unmute" } else { "Mute" };
            square
                .cursor_pointer()
                .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
                .tooltip(kit::text_tooltip(format!("{verb} {name}").into()))
                .key_stop()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sysmon.update(cx, |sysmon, cx| match which {
                        Slider::Mic => sysmon.request_mic_toggle(cx),
                        _ => sysmon.request_mute_toggle(cx),
                    });
                }))
        } else {
            square
        };
        let track = controls::track_stash();
        let grip = track.clone();
        div()
            .flex()
            .items_center()
            .child(square)
            .child(
                // taller than the track it holds, so it is easy to grab
                div()
                    .id(SharedString::from(format!("quick-{name}-slider")))
                    .key_stop()
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if let Some(way) = crate::keys::slide(&event.keystroke) {
                            let percent = (i32::from(percent) + 5 * way).clamp(0, 100);
                            this.slide(which, percent as u8, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .flex_1()
                    .h(px(TARGET))
                    // the gaps beside the track, for the outline
                    .px(px(design::SPACE_SM))
                    .rounded(px(design::RADIUS_CONTROL))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(controls::slider_track_on(theme.inset, percent, track))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.dragging = Some((which, grip.clone()));
                            if let Some(percent) = grip
                                .get()
                                .and_then(|bounds| controls::value_at(event.position.x, bounds))
                            {
                                this.slide(which, percent, cx);
                            }
                        }),
                    ),
            )
            .child(
                div()
                    .w(px(40.))
                    .flex_none()
                    .text_right()
                    .text_size(px(design::TEXT_BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme.text))
                    .child(format!("{percent}%")),
            )
            .children(self.device_arrow(which, cx))
    }

    /// Leads to the devices, when there are some to choose between. A
    /// slider beside one with an arrow keeps the same room free, so
    /// their tracks line up.
    fn device_arrow(&self, which: Slider, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let several = |direction| self.devices(direction).nth(1).is_some();
        if !several(Direction::Output) && !several(Direction::Input) {
            return None;
        }
        let space = || div().w(px(TILE_ARROW)).ml(px(design::SPACE_SM)).flex_none();
        let (direction, label) = match which {
            Slider::Volume => (Direction::Output, "Choose where sound plays"),
            Slider::Mic => (Direction::Input, "Choose a microphone"),
            Slider::Brightness => return Some(space().into_any_element()),
        };
        let space = space();
        if !several(direction) {
            return Some(space.into_any_element());
        }
        Some(
            space
                .id(label)
                .h(px(TARGET))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(design::RADIUS_CONTROL))
                .cursor_pointer()
                .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
                .tooltip(kit::text_tooltip(label.into()))
                .child(
                    svg()
                        .path("icons/chevron-right.svg")
                        .size(px(16.))
                        .text_color(rgb(crate::theme::current().text)),
                )
                .key_stop()
                .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Sound(direction), cx)))
                .into_any_element(),
        )
    }

    fn sound_page(&self, direction: Direction, cx: &mut Context<Self>) -> Div {
        let theme = crate::theme::current();
        let (title, kind) = match direction {
            Direction::Output => ("Sound output", "icons/volume.svg"),
            Direction::Input => ("Microphone", "icons/mic.svg"),
        };
        let rows: Vec<_> = self
            .devices(direction)
            .map(|device| {
                let (id, current) = (device.id, device.current);
                let color = rgb(if current { theme.accent } else { theme.text });
                let icon = |path| svg().path(path).size(px(18.)).flex_none().text_color(color);
                div()
                    .id(SharedString::from(format!("device-{id}")))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(design::SPACE_MD))
                    .min_h(px(52.))
                    .px(px(design::SPACE_LG))
                    .py(px(design::SPACE_SM))
                    .rounded(px(design::RADIUS_INNER))
                    .bg(rgb(theme.surface))
                    .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
                    .cursor_pointer()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(color)
                    .when(current, |el| el.font_weight(FontWeight::SEMIBOLD))
                    .child(icon(kind))
                    .child(div().flex_1().min_w_0().child(device.name.clone()))
                    .when(current, |el| el.child(icon("icons/check.svg")))
                    .key_stop()
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.choose_device(id, direction, cx)),
                    )
            })
            .collect();
        page().child(kit::back_header(title, Self::back(cx))).child(self.follow.keep(
            div()
                .id("sound-devices")
                .flex()
                .flex_col()
                .gap(px(design::SPACE_SM))
                .max_h(px(400.))
                .overflow_y_scroll()
                .when(rows.is_empty(), |el| el.child(kit::card_note("No devices found.")))
                .children(rows),
        ))
    }

    fn tiles(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let sysmon = self.sysmon.read(cx);
        let network = sysmon
            .network
            .as_ref()
            .map(|network| (network.wifi_enabled, wifi_status(network)));
        let bluetooth = sysmon
            .bluetooth
            .as_ref()
            .map(|state| (state.enabled, bluetooth_status(state)));
        let settings = self.settings.read(cx);
        // what is in force now, quiet hours included
        let dnd = self.notifications.read(cx).dnd_effective();
        let hours = quiet_hours(&settings.notifications)
            .map(|hours| hours_label(hours, settings.clock.twelve_hour));
        let dnd_status =
            hours.unwrap_or_else(|| if dnd { "On" } else { "Off" }.to_string());
        let night = (
            settings.night_light.enabled,
            settings.night_light.window_start.is_some()
                && settings.night_light.window_end.is_some(),
        );

        let mut tiles = Vec::new();
        if let Some((on, status)) = network {
            tiles.push(tile(
                "wifi",
                "icons/wifi.svg",
                "Wi-Fi",
                status,
                on,
                cx.listener(|this, _, _, cx| {
                    this.sysmon
                        .update(cx, |sysmon, cx| sysmon.request_wifi_toggle(cx));
                }),
                Some((
                    "Networks",
                    Box::new(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let (sysmon, geometry) = (this.sysmon.clone(), this.geometry);
                        let back = Self::back(cx);
                        let page = cx.new(|cx| {
                            WifiPanelView::new(sysmon, window, cx, geometry).embedded(back)
                        });
                        this.go(Page::Wifi(page), cx);
                    })),
                )),
            ));
        }
        if let Some((on, status)) = bluetooth {
            tiles.push(tile(
                "bluetooth",
                "icons/bluetooth.svg",
                "Bluetooth",
                status,
                on,
                cx.listener(|this, _, _, cx| {
                    this.sysmon
                        .update(cx, |sysmon, cx| sysmon.request_bluetooth_toggle(cx));
                }),
                Some((
                    "Devices",
                    Box::new(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let (sysmon, geometry) = (this.sysmon.clone(), this.geometry);
                        let back = Self::back(cx);
                        let page = cx.new(|cx| {
                            BluetoothPanelView::new(sysmon, window, cx, geometry).embedded(back)
                        });
                        this.go(Page::Bluetooth(page), cx);
                    })),
                )),
            ));
        }
        tiles.push(tile(
            "dnd",
            "icons/bell.svg",
            "Do not disturb",
            dnd_status,
            dnd,
            cx.listener(|this, _, _, cx| {
                this.notifications.update(cx, |state, cx| state.toggle_dnd(cx));
            }),
            Some((
                "Do not disturb options",
                Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                    let settings = this.settings.clone();
                    let options = cx.new(|cx| DndOptions::new(settings, cx));
                    this.go(Page::Dnd(options), cx);
                })),
            )),
        ));
        tiles.push(tile(
            "night-light",
            "icons/moon.svg",
            "Night light",
            on_status(night.0, night.1, "Scheduled").into(),
            night.0,
            cx.listener(|this, _, _, cx| {
                this.settings.update(cx, |settings, cx| {
                    let on = !settings.night_light.enabled;
                    settings.set_night_light_enabled(on, cx);
                });
            }),
            Some((
                "Night light options",
                Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                    let (settings, back) = (this.settings.clone(), Self::back(cx));
                    let options = cx.new(|cx| NightOptions::new(settings, back, cx));
                    this.go(Page::NightLight(options), cx);
                })),
            )),
        ));
        // last, so it has a row to itself when all the others show
        if let Some(awake) = keep_awake::shared(cx) {
            let twelve_hour = self.settings.read(cx).clock.twelve_hour;
            let state = awake.read(cx);
            let (on, status) = (state.is_on(), state.status(twelve_hour));
            let switch = awake.clone();
            tiles.push(tile(
                "keep-awake",
                "icons/cup.svg",
                "Keep awake",
                status,
                on,
                move |_, _, cx| switch.update(cx, |awake, cx| awake.toggle(cx)),
                Some((
                    "Keep awake options",
                    Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.go(Page::KeepAwake(awake.clone()), cx);
                    })),
                )),
            ));
        }
        tiles
    }

    fn profiles(&self, current: PowerProfile, cx: &mut Context<Self>) -> Div {
        let theme = crate::theme::current();
        div()
            .flex()
            .flex_col()
            .gap(px(design::SPACE_SM))
            .child(kit::card_title("Power profile"))
            .child(
                div()
                    .flex()
                    .gap(px(design::SPACE_XS))
                    .p(px(design::SPACE_XS))
                    .rounded(px(design::RADIUS_INNER))
                    .bg(rgb(theme.inset))
                    .children(PROFILES.into_iter().map(|profile| {
                        let chosen = profile == current;
                        div()
                            .id(SharedString::from(format!("quick-{}", profile.as_str())))
                            .flex_1()
                            .h(px(TARGET))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(design::RADIUS_CONTROL))
                            .text_size(px(design::TEXT_BODY))
                            .cursor_pointer()
                            .map(|el| {
                                if chosen {
                                    el.bg(rgb(theme.accent))
                                        .text_color(rgb(theme.accent_text))
                                        .font_weight(FontWeight::SEMIBOLD)
                                } else {
                                    el.text_color(rgb(theme.text)).hover(|el| {
                                        el.bg(rgb(crate::theme::current().surface))
                                    })
                                }
                            })
                            .child(match profile {
                                PowerProfile::PowerSaver => "Power saver",
                                PowerProfile::Balanced => "Balanced",
                                PowerProfile::Performance => "Performance",
                            })
                            .key_stop()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sysmon.update(cx, |sysmon, cx| {
                                    sysmon.request_power_profile(profile, cx)
                                });
                            }))
                    })),
            )
    }

    fn main_page(&self, cx: &mut Context<Self>) -> Div {
        let sysmon = self.sysmon.read(cx);
        let (volume, brightness, mic) = (sysmon.volume, sysmon.brightness, sysmon.mic);
        let (profile, battery) = (sysmon.power_profile, sysmon.battery);

        let mut tiles = self.tiles(cx).into_iter();
        let mut rows = Vec::new();
        while let Some(first) = tiles.next() {
            rows.push(
                div()
                    .flex()
                    .gap(px(design::SPACE_SM))
                    .child(first)
                    .children(tiles.next()),
            );
        }

        let arrows = self.device_arrow(Slider::Brightness, cx).is_some();
        let mut sliders = Vec::new();
        if let Some(volume) = volume {
            sliders.push(self.slider(Slider::Volume, volume.percent, Some(volume.muted), cx));
        }
        if let Some(brightness) = brightness {
            sliders.push(self.slider(Slider::Brightness, brightness.percent, None, cx));
        }
        if let Some(mic) = mic {
            sliders.push(self.slider(Slider::Mic, mic.percent, Some(mic.muted), cx));
        }

        page()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(design::SPACE_SM))
                    .children(rows),
            )
            .when(!sliders.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .p(px(design::SPACE_XS))
                        // an arrow at the end has its own room
                        .when(!arrows, |el| el.pr(px(design::SPACE_LG)))
                        .rounded(px(design::RADIUS_INNER))
                        .bg(rgb(crate::theme::current().surface))
                        .children(sliders),
                )
            })
            .children(profile.map(|profile| self.profiles(profile, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(design::SPACE_SM))
                    .child(div().flex_1().min_w_0().children(battery.map(battery_line)))
                    .child(
                        // named: a gear alone went unnoticed. The bar's button
                        // is the sliders, so a gear always means Settings
                        square_button("quick-all-settings", "icons/gear.svg")
                            .w_auto()
                            .px(px(design::SPACE_MD))
                            .gap(px(design::SPACE_SM))
                            .text_size(px(design::TEXT_BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(crate::theme::current().text))
                            .child("All settings")
                            .key_stop()
                            .on_click(|_, _, cx| {
                                crate::panel::switch_panel(PanelKind::Settings, cx)
                            }),
                    )
                    .child(
                        square_button("quick-power", "icons/power.svg")
                            .tooltip(kit::text_tooltip("Power options".into()))
                            .key_stop()
                            .on_click(cx.listener(|this, _, _, cx| this.go(Page::Power, cx))),
                    ),
            )
    }

    fn dnd_page(&self, options: Entity<DndOptions>, cx: &mut Context<Self>) -> Div {
        let on = self.notifications.read(cx).dnd_effective();
        page()
            .child(
                kit::back_header("Do not disturb", Self::back(cx)).child(
                    controls::header_switch(
                        "dnd-toggle",
                        on,
                        cx.listener(|this, _, _, cx| {
                            this.notifications.update(cx, |state, cx| state.toggle_dnd(cx));
                        }),
                    ),
                ),
            )
            .child(options)
    }

    fn keep_awake_page(&self, awake: Entity<KeepAwake>, cx: &mut Context<Self>) -> Div {
        let theme = crate::theme::current();
        let state = awake.read(cx);
        let (on, length) = (state.is_on(), state.length());
        let status = state.status(self.settings.read(cx).clock.twelve_hour);
        let rows = Length::ALL.map(|choice| {
            let current = length == Some(choice);
            let color = rgb(if current { theme.accent } else { theme.text });
            let awake = awake.clone();
            div()
                .id(SharedString::from(format!("awake-{choice:?}")))
                .flex()
                .items_center()
                .gap(px(design::SPACE_MD))
                .min_h(px(52.))
                .px(px(design::SPACE_LG))
                .py(px(design::SPACE_SM))
                .rounded(px(design::RADIUS_INNER))
                .bg(rgb(theme.surface))
                .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
                .cursor_pointer()
                .text_size(px(design::TEXT_BODY))
                .text_color(color)
                .when(current, |el| el.font_weight(FontWeight::SEMIBOLD))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(choice.label())
                        .when(current && choice != Length::UntilTurnedOff, |el| {
                            el.child(
                                kit::card_note(&status).font_weight(FontWeight::NORMAL),
                            )
                        }),
                )
                .when(current, |el| {
                    el.child(
                        svg()
                            .path("icons/check.svg")
                            .size(px(18.))
                            .flex_none()
                            .text_color(color),
                    )
                })
                .key_stop()
                .on_click(move |_, _, cx| {
                    awake.update(cx, |awake, cx| awake.turn_on(choice, cx));
                })
        });
        page()
            .child(
                kit::back_header("Keep awake", Self::back(cx)).child(controls::header_switch(
                    "awake-toggle",
                    on,
                    move |_, _, cx| awake.update(cx, |awake, cx| awake.toggle(cx)),
                )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(design::SPACE_SM))
                    .children(rows),
            )
            .child(kit::card_note(
                "Stops the screen from locking or turning off when idle. Locking the screen \
                 turns this off. The computer can still sleep, such as when you close the lid.",
            ))
    }

    fn power_page(&self, cx: &mut Context<Self>) -> Div {
        let row = |act: PowerAct, height: f32, cx: &mut Context<Self>| {
            let theme = crate::theme::current();
            div()
                .id(SharedString::from(format!("power-{act:?}")))
                .flex_1()
                .flex_none()
                .h(px(height))
                .px(px(design::SPACE_LG))
                .flex()
                .items_center()
                .gap(px(design::SPACE_MD))
                .rounded(px(design::RADIUS_INNER))
                .bg(rgb(theme.surface))
                .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
                .cursor_pointer()
                .text_size(px(design::TEXT_BODY))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme.text))
                .child(power_icon(act))
                .child(act.label())
                .key_stop()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if act.asks() {
                        this.asking = Some(act);
                        cx.notify();
                    } else {
                        act.run(cx);
                    }
                }))
        };
        let quick = [PowerAct::Lock, PowerAct::Suspend]
            .map(|act| div().flex_1().min_w_0().child(row(act, TILE, cx)));
        let ending = [PowerAct::LogOut, PowerAct::Restart, PowerAct::ShutDown].map(|act| {
            if self.asking == Some(act) {
                self.question(act, cx).into_any_element()
            } else {
                row(act, 52., cx).into_any_element()
            }
        });
        page()
            .child(kit::back_header("Power", Self::back(cx)))
            .child(div().flex().gap(px(design::SPACE_SM)).children(quick))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(design::SPACE_SM))
                    .children(ending),
            )
    }

    /// Takes the place of the clicked row. Its buttons sit below where
    /// that row was, so a double click lands on the words.
    fn question(&self, act: PowerAct, cx: &mut Context<Self>) -> Div {
        let theme = crate::theme::current();
        let answer = |id: &'static str, label: &'static str, bg: u32, fg: u32| {
            div()
                .id(id)
                .flex_1()
                .h(px(TARGET))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(design::RADIUS_CONTROL))
                .bg(rgb(bg))
                .text_color(rgb(fg))
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .child(label)
        };
        div()
            .p(px(design::SPACE_LG))
            .flex()
            .flex_col()
            .gap(px(design::SPACE_MD))
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(theme.surface))
            .text_size(px(design::TEXT_BODY))
            .text_color(rgb(theme.text))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(design::SPACE_MD))
                    .child(power_icon(act))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("{} now?", act.label())),
                            )
                            .child("Unsaved work in open apps may be lost."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(design::SPACE_SM))
                    .child(
                        answer("power-cancel", "Cancel", theme.inset, theme.text).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.asking = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        answer(
                            "power-confirm",
                            act.label(),
                            crate::theme::URGENT,
                            theme.accent_text,
                        )
                        .key_stop()
                        .on_click(move |_, _, cx| act.run(cx)),
                    ),
            )
    }
}

fn page() -> Div {
    div()
        .flex()
        .flex_col()
        .p(px(design::SPACE_XL))
        .gap(px(design::SPACE_LG))
}

fn power_icon(act: PowerAct) -> gpui::Svg {
    svg()
        .path(act.icon())
        .size(px(18.))
        .flex_none()
        .text_color(rgb(crate::theme::current().text))
}

fn square_button(id: &'static str, icon: &'static str) -> Stateful<Div> {
    let theme = crate::theme::current();
    div()
        .id(id)
        .size(px(TARGET))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(design::RADIUS_INNER))
        .bg(rgb(theme.surface))
        .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
        .cursor_pointer()
        .child(svg().path(icon).size(px(18.)).text_color(rgb(theme.text)))
}

type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A switch that fills when it is on. One with a list has an arrow
/// beside the switch, never inside it.
fn tile(
    id: &'static str,
    icon: &'static str,
    name: &'static str,
    status: String,
    on: bool,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    list: Option<(&'static str, OnClick)>,
) -> Div {
    let theme = crate::theme::current();
    let (bg, fg) = if on {
        (theme.accent, theme.accent_text)
    } else {
        (theme.surface, theme.text)
    };
    div()
        .flex_1()
        .min_w_0()
        .h(px(TILE))
        .flex()
        .rounded(px(design::RADIUS_INNER))
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .child(
            div()
                .id(SharedString::from(format!("tile-{id}")))
                .flex_1()
                .min_w_0()
                .h_full()
                .pl(px(design::SPACE_MD))
                .map(|el| {
                    // the outline follows the corners
                    if list.is_some() {
                        el.rounded_l(px(design::RADIUS_INNER))
                    } else {
                        el.rounded(px(design::RADIUS_INNER))
                    }
                })
                .flex()
                .items_center()
                .gap(px(design::SPACE_SM))
                .cursor_pointer()
                .child(
                    svg()
                        .path(icon)
                        .size(px(18.))
                        .flex_none()
                        .text_color(rgb(fg)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(design::TEXT_BODY))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(name),
                        )
                        .child(
                            div()
                                .text_size(px(design::TEXT_SMALL))
                                .truncate()
                                .child(status),
                        ),
                )
                .key_stop()
                .on_click(toggle),
        )
        .children(list.map(|(label, open)| {
            div()
                .id(SharedString::from(format!("tile-{id}-list")))
                .w(px(TILE_ARROW))
                .h_full()
                .rounded_r(px(design::RADIUS_INNER))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .border_l_1()
                .border_color(gpui::Hsla::from(rgb(fg)).opacity(0.25))
                .cursor_pointer()
                .tooltip(kit::text_tooltip(label.into()))
                .child(
                    svg()
                        .path("icons/chevron-right.svg")
                        .size(px(16.))
                        .text_color(rgb(fg)),
                )
                .key_stop()
                .on_click(move |event, window, cx| open(event, window, cx))
        }))
}

fn battery_line(battery: Battery) -> Div {
    let theme = crate::theme::current();
    let low = battery.percent <= 15 && !battery.on_ac;
    let color = if low { crate::theme::URGENT } else { theme.text };
    let status = battery_status(&battery);
    let icon =
        crate::bar::battery_icon_svg(battery.percent, battery.charging, battery.on_ac);
    div()
        .flex()
        .items_center()
        .gap(px(design::SPACE_SM))
        .text_size(px(design::TEXT_BODY))
        .text_color(rgb(color))
        .child(
            svg()
                .data(&icon)
                .size(px(18.))
                .flex_none()
                .text_color(rgb(color)),
        )
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("{}%", battery.percent.min(100))),
        )
        .child(div().min_w_0().truncate().child(status))
}

fn battery_status(battery: &Battery) -> &'static str {
    if battery.percent >= 100 {
        "Full"
    } else if battery.charging {
        "Charging"
    } else if battery.on_ac {
        "Plugged in"
    } else {
        "On battery"
    }
}

fn on_status(on: bool, scheduled: bool, schedule: &'static str) -> &'static str {
    match (on, scheduled) {
        (false, _) => "Off",
        (true, false) => "On",
        (true, true) => schedule,
    }
}

fn wifi_status(network: &NetworkState) -> String {
    match network.ssid.as_deref() {
        _ if !network.wifi_enabled => "Off".into(),
        Some(ssid) if !ssid.is_empty() => ssid.into(),
        // a hidden network broadcasts no name
        _ if network.wifi => "Connected".into(),
        _ => "Not connected".into(),
    }
}

fn bluetooth_status(state: &BluetoothState) -> String {
    let mut connected = state.devices.iter().filter(|device| device.connected);
    match (connected.next(), connected.count()) {
        _ if !state.enabled => "Off".into(),
        (None, _) => "Not connected".into(),
        (Some(device), 0) => device.alias.clone(),
        (Some(_), more) => format!("{} devices", more + 1),
    }
}

impl Render for QuickPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.page.clone() {
            Page::Main => self.main_page(cx),
            Page::Wifi(page) => div().child(page),
            Page::Bluetooth(page) => div().child(page),
            Page::Dnd(options) => self.dnd_page(options, cx),
            Page::NightLight(page) => div().child(page),
            Page::KeepAwake(awake) => self.keep_awake_page(awake, cx),
            Page::Sound(direction) => self.sound_page(direction, cx),
            Page::Power => self.power_page(cx),
        };
        let content = content
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                // a release outside the panel is never heard here
                if event.pressed_button != Some(MouseButton::Left) {
                    this.dragging = None;
                }
                if let Some((which, track)) = &this.dragging
                    && let Some(percent) = track
                        .get()
                        .and_then(|bounds| controls::value_at(event.position.x, bounds))
                {
                    this.slide(*which, percent, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = None),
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

/// How long until the devices are read again, if nothing asks sooner.
/// `hinted` is whether something asked for the last read, and `used`
/// whether its list could be used.
fn devices_wait(hinted: bool, used: bool, live: bool) -> Duration {
    if hinted || !used || !live {
        DEVICES_AGAIN
    } else {
        DEVICES_CHECK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_read_again_soon_only_when_the_list_may_be_old() {
        assert_eq!(devices_wait(false, true, true), DEVICES_CHECK);
        assert_eq!(devices_wait(true, true, true), DEVICES_AGAIN, "just changed");
        assert_eq!(devices_wait(false, false, true), DEVICES_AGAIN, "failed or ignored");
        assert_eq!(devices_wait(false, true, false), DEVICES_AGAIN, "no events");
    }

    #[test]
    fn only_what_closes_apps_asks_first() {
        let asks = |act: PowerAct| act.asks();
        assert!(!asks(PowerAct::Lock) && !asks(PowerAct::Suspend));
        assert!(asks(PowerAct::LogOut) && asks(PowerAct::Restart) && asks(PowerAct::ShutDown));
    }

    #[test]
    fn a_schedule_shows_only_while_it_is_on() {
        assert_eq!(on_status(false, true, "Scheduled"), "Off");
        assert_eq!(on_status(true, true, "Scheduled"), "Scheduled");
        assert_eq!(on_status(true, false, "Scheduled"), "On");
    }

    #[test]
    fn the_bluetooth_tile_names_one_device_and_counts_more() {
        let device = |alias: &str, connected| crate::sysmon::BluetoothDevice {
            mac: alias.into(),
            alias: alias.into(),
            connected,
            paired: true,
            trusted: true,
            battery: None,
        };
        let mut state = BluetoothState {
            enabled: true,
            devices: vec![device("Mouse", false)],
        };
        assert_eq!(bluetooth_status(&state), "Not connected");
        state.devices.push(device("Headphones", true));
        assert_eq!(bluetooth_status(&state), "Headphones");
        state.devices.push(device("Keyboard", true));
        assert_eq!(bluetooth_status(&state), "2 devices");
        state.enabled = false;
        assert_eq!(bluetooth_status(&state), "Off");
    }
}

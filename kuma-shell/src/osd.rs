//! The OSD: a small card, centered under the bar, for the changes a
//! user makes blind: volume, mute, mic, brightness, the notification
//! bell's sleep, the power profile. It watches SysMon and Settings and
//! diffs snapshots, so both the shell's own optimistic writes and
//! external changes (a keybind running wpctl, a hardware key) light it
//! up, and repeated changes re-arm the one window instead of stacking.

use std::collections::VecDeque;
use std::time::Duration;

use gpui::{
    App, AppContext, Context, Entity, Render, Window, WindowHandle, WindowOptions, div,
    layer_shell::Anchor, prelude::*, px, relative, rgb, rgba, size, svg,
};

use kuma_platform::design;

use crate::panel::PanelHost;
use crate::settings::Settings;
use crate::sysmon::{Brightness, Mic, PowerProfile, SysMon, Volume};

/// How long the OSD hangs after the last change.
const OSD_DURATION: Duration = Duration::from_millis(1500);
/// A message is read, not glanced at.
const MESSAGE_DURATION: Duration = Duration::from_secs(4);
/// The window is as wide as the card; the height refines itself to the
/// content (the toast's measured-height flow).
const OSD_WIDTH: f32 = 280.;
const OSD_HEIGHT: f32 = 48.;
/// How many changed cards may wait in line: a slider drag against a
/// fast poll must not bank a minute of stale cards.
const PENDING_CARDS: usize = 4;

/// One card's content: what changed, how much, and whether to shout.
#[derive(Clone, Debug, PartialEq)]
pub struct OsdContent {
    icon: &'static str,
    /// The channel's name; the DDC cards name the panel the change
    /// meant ("Brightness (LG HDR 4K)").
    label: String,
    value: String,
    /// The bar's fill, 0..=100; None means no bar (the microphone).
    percent: Option<u8>,
    urgent: bool,
    /// Whether the card needs its label. The icon is enough for the
    /// volume and the laptop's own brightness. It cannot say which
    /// monitor, or tell what else changed.
    named: bool,
}

/// The slice of session state the OSD watches: a change in any of it
/// is a change a user made blind.
#[derive(Clone, Default, PartialEq, Debug)]
struct OsdSnapshot {
    volume: Option<Volume>,
    mic: Option<Mic>,
    brightness: Option<Brightness>,
    dnd: Option<bool>,
    profile: Option<PowerProfile>,
    /// The external panels' last-known percents, same diff contract
    /// as the internal brightness: a panel that appeared or dropped
    /// is a probe's doing, not a thing the user did.
    ddc: Vec<crate::ddc::DdcPanel>,
}

fn snapshot_of(sysmon: &SysMon, settings: &Settings) -> OsdSnapshot {
    OsdSnapshot {
        volume: sysmon.volume,
        mic: sysmon.mic,
        brightness: sysmon.brightness,
        dnd: Some(settings.notifications.dnd),
        profile: sysmon.power_profile,
        ddc: sysmon.ddc.clone(),
    }
}

/// The cards for one tick's changes, priority order; empty when the
/// two snapshots agree (the full poll notifies even when nothing
/// moved). Every arm needs a previous value to diff against: a first
/// sighting is the startup fill (a slow first read landing a poll
/// late), not a thing the user did. Several changed channels queue a
/// card each: the stage shows them in turn instead of dropping every
/// change but the loudest.
fn content_for_change(before: OsdSnapshot, after: OsdSnapshot) -> Vec<OsdContent> {
    let mut changes = Vec::new();
    if before.volume != after.volume
        && let Some(volume) = after.volume
        && before.volume.is_some()
    {
        changes.push(volume_content(volume));
    }
    if before.brightness != after.brightness
        && let Some(brightness) = after.brightness
        && before.brightness.is_some()
    {
        changes.push(brightness_content(brightness));
    }
    if let Some(content) = ddc_change(&before.ddc, &after.ddc) {
        changes.push(content);
    }
    if before.mic != after.mic
        && let Some(mic) = after.mic
        && before.mic.is_some()
    {
        changes.push(mic_content(mic));
    }
    if before.profile != after.profile
        && let Some(profile) = after.profile
        && before.profile.is_some()
    {
        changes.push(profile_content(profile));
    }
    if before.dnd != after.dnd
        && let Some(dnd) = after.dnd
        && before.dnd.is_some()
    {
        changes.push(dnd_content(dnd));
    }
    changes
}

fn volume_content(volume: Volume) -> OsdContent {
    OsdContent {
        icon: "icons/volume.svg",
        label: "Volume".into(),
        value: if volume.muted {
            "Muted".into()
        } else {
            format!("{}%", volume.percent)
        },
        percent: Some(volume.percent),
        urgent: volume.muted,
        named: false,
    }
}

fn mic_content(mic: Mic) -> OsdContent {
    OsdContent {
        icon: "icons/mic.svg",
        label: "Microphone".into(),
        value: if mic.muted {
            "Muted".into()
        } else {
            "On".into()
        },
        percent: None,
        urgent: mic.muted,
        named: true,
    }
}

fn brightness_content(brightness: Brightness) -> OsdContent {
    brightness_card("Brightness".into(), brightness.percent, false)
}

/// The card for one panel's brightness; the DDC cards name the
/// panel the drag meant.
fn brightness_card(label: String, percent: u8, named: bool) -> OsdContent {
    OsdContent {
        icon: "icons/brightness.svg",
        label,
        value: format!("{percent}%"),
        percent: Some(percent),
        urgent: false,
        named,
    }
}

/// The first DDC panel whose live percent moved between the two
/// snapshots, as the card for it. One card per tick: several
/// panels moving in one pass (never a user's doing) queue in turn
/// like several channels would. A panel that appeared, dropped, or
/// lost its reading is a probe's doing: no percent to diff, no
/// card.
fn ddc_change(
    before: &[crate::ddc::DdcPanel],
    after: &[crate::ddc::DdcPanel],
) -> Option<OsdContent> {
    for panel in after {
        let Some(percent) = panel.percent else {
            continue;
        };
        let Some(previous) = before.iter().find(|p| p.display == panel.display) else {
            continue;
        };
        if previous.percent.is_some() && previous.percent != Some(percent) {
            return Some(brightness_card(
                format!("Brightness ({})", panel.model),
                percent,
                true,
            ));
        }
    }
    None
}

fn profile_content(profile: PowerProfile) -> OsdContent {
    OsdContent {
        icon: "icons/power-profile.svg",
        label: "Power Profile".into(),
        value: profile.title().into(),
        percent: None,
        urgent: profile == PowerProfile::Performance,
        named: true,
    }
}

fn dnd_content(dnd: bool) -> OsdContent {
    OsdContent {
        icon: "icons/bell.svg",
        label: "Do Not Disturb".into(),
        value: if dnd { "On".into() } else { "Off".into() },
        percent: None,
        urgent: dnd,
        named: true,
    }
}

fn keep_awake_content(status: String) -> OsdContent {
    OsdContent {
        icon: "icons/cup.svg",
        label: "Keep awake".into(),
        value: status,
        percent: None,
        urgent: false,
        named: true,
    }
}

/// A sentence on its own: what a click could not do.
fn message_content(text: String) -> OsdContent {
    OsdContent {
        icon: "icons/alert.svg",
        label: text,
        value: String::new(),
        percent: None,
        urgent: true,
        named: true,
    }
}

/// The OSD, for whatever has something to say (see [`say`]).
struct Speaker(Entity<Osd>);

impl gpui::Global for Speaker {}

/// Answer a click with a message. It is not a notification: it must
/// show during Do Not Disturb, and is not worth keeping. Deferred,
/// since the caller may be in the middle of any window's update.
pub fn say(text: impl Into<String>, cx: &mut App) {
    show(message_content(text.into()), cx);
}

/// Keep awake was turned on or off by a shortcut, and nothing else on
/// screen may say so.
pub fn say_keep_awake(status: String, cx: &mut App) {
    show(keep_awake_content(status), cx);
}

fn show(content: OsdContent, cx: &mut App) {
    let Some(osd) = cx.try_global::<Speaker>().map(|speaker| speaker.0.clone()) else {
        return;
    };
    cx.defer(move |cx| osd.update(cx, |osd, cx| osd.show(content, cx)));
}

pub struct Osd {
    sysmon: Entity<SysMon>,
    settings: Entity<Settings>,
    /// The previous snapshot: first sight records, later ones diff.
    last: Option<OsdSnapshot>,
    window: Option<WindowHandle<OsdView>>,
    /// Cards waiting for the stage when one tick changed several
    /// channels: the visible card's clock shows them in turn.
    pending: VecDeque<OsdContent>,
    /// Bumped on every show; the expiry timer only dismisses the
    /// generation it was armed for, so re-shows outlive stale timers.
    generation: u64,
}

impl Osd {
    pub fn new(sysmon: Entity<SysMon>, settings: Entity<Settings>) -> Self {
        Osd {
            sysmon,
            settings,
            last: None,
            window: None,
            pending: VecDeque::new(),
            generation: 0,
        }
    }

    /// The observers' body: take the new snapshot, and a change
    /// (and only a change) raises the card.
    fn reconcile(&mut self, cx: &mut Context<Self>) {
        let next = snapshot_of(self.sysmon.read(cx), self.settings.read(cx));
        // the all-empty snapshot is the state before the poll's first
        // confirmed read lands, not a thing that happened: recording
        // it as first sight would turn the startup fill into a toast
        if self.last.is_none() && next == OsdSnapshot::default() {
            return;
        }
        match self.last.replace(next.clone()) {
            // the first real snapshot says nothing: showing "Volume
            // 64%" at login is noise, not feedback
            None => {}
            Some(before) => {
                let mut changes = content_for_change(before, next);
                if !changes.is_empty() {
                    if let Some(first) = changes.first() {
                        log::info!("osd: {} {}", first.label, first.value);
                    }
                    // this tick's first change takes the stage now; its
                    // siblings precede any older waiters (a fresh card
                    // must not stand behind a stale one), and the line
                    // stays capped: a drag must not bank a minute of
                    // cards
                    let first = changes.remove(0);
                    for card in changes.into_iter().rev() {
                        self.pending.push_front(card);
                    }
                    while self.pending.len() > PENDING_CARDS {
                        self.pending.pop_front();
                    }
                    self.show(first, cx);
                }
            }
        }
    }

    /// The stage's turn: show the next waiting card (which re-arms the
    /// clock), or, with nothing waiting, take the card down.
    fn show_next(&mut self, cx: &mut Context<Self>) {
        match self.pending.pop_front() {
            Some(content) => self.show(content, cx),
            None => self.dismiss(cx),
        }
    }

    fn show(&mut self, content: OsdContent, cx: &mut Context<Self>) {
        // with no displays there is nothing to show the card on; the
        // next card rides the watch's recreation like every surface
        if cx.displays().is_empty() {
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        let duration = if content.value.is_empty() {
            MESSAGE_DURATION
        } else {
            OSD_DURATION
        };
        // the card is pushed into the view, never read back from this
        // entity: the window's first render happens inside open_window,
        // while this update is still on the stack
        match &mut self.window {
            Some(handle) => {
                let content = content.clone();
                if let Err(err) = handle.update(cx, |view, _, cx| {
                    view.content = Some(content);
                    cx.notify();
                }) {
                    // a dead handle (the card's surface died with its
                    // output) must not wedge the OSD shut forever: the
                    // next card opens a fresh window
                    self.window = None;
                    log::error!("osd update failed: {err:#}");
                }
            }
            None => {
                // the card hangs off the bar's inner face, whichever
                // edge the bar hangs from
                let (position, edge) = cx
                    .try_global::<PanelHost>()
                    .map(|host| {
                        let bar = host.toast_bar(cx);
                        (bar.position, bar.bar_edge)
                    })
                    .unwrap_or((crate::settings::BarPosition::default(), 0.));
                match cx.open_window_sync(osd_window_options(edge + 8., position), |_, cx| {
                    cx.new(|_| OsdView {
                        content: Some(content.clone()),
                        height: OSD_HEIGHT,
                    })
                }) {
                    Ok(handle) => self.window = Some(handle),
                    Err(err) => log::error!("failed to open osd window: {err:#}"),
                }
            }
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.show_next(cx);
                }
            });
        })
        .detach();
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.window.take() {
            crate::panel::defer_close(
                Box::new(move |cx| {
                    if let Err(err) = handle.update(cx, |_, window, _| window.remove_window()) {
                        log::error!("closing osd failed: {err:#}");
                    }
                }),
                cx,
            );
        }
    }
}

/// Wire the OSD to its sources: every notify is a chance to diff.
pub fn run(osd: &Entity<Osd>, sysmon: &Entity<SysMon>, settings: &Entity<Settings>, cx: &mut App) {
    cx.set_global(Speaker(osd.clone()));
    let watcher = osd.clone();
    cx.observe(sysmon, move |_, cx| {
        watcher.update(cx, |osd, cx| osd.reconcile(cx));
    })
    .detach();
    let watcher = osd.clone();
    cx.observe(settings, move |_, cx| {
        watcher.update(cx, |osd, cx| osd.reconcile(cx));
    })
    .detach();
}

/// The card, hanging centered under the bar: icon, name, value, and a
/// bar where there is a quantity to show. The content arrives pushed
/// from `Osd` (this view reads no entity), so it can render safely
/// inside the window's opening update.
pub struct OsdView {
    content: Option<OsdContent>,
    /// The live window height: refined by the measured-height flow.
    height: f32,
}

impl Render for OsdView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(content) = self.content.clone() else {
            return div().size_full();
        };
        let color = if content.urgent {
            crate::theme::URGENT
        } else {
            crate::theme::current().accent
        };
        let icon_color = if content.urgent {
            crate::theme::URGENT
        } else {
            crate::theme::current().text
        };
        let theme = crate::theme::current();
        let named = content.named;
        let track = content.percent.map(|percent| {
            div()
                .h(px(design::TRACK))
                .rounded_full()
                .bg(rgb(theme.surface))
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(percent as f32 / 100.))
                        .rounded_full()
                        .bg(rgb(color)),
                )
        });
        // a named card keeps its level on a line below: a monitor's
        // name leaves no room beside it
        let (inline, below) = if named { (None, track) } else { (track, None) };
        let card = div()
            .w(px(OSD_WIDTH))
            .min_h(px(OSD_HEIGHT))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(design::SPACE_SM))
            .px(px(design::SPACE_XL))
            .py(px(design::SPACE_MD))
            .rounded(px(OSD_HEIGHT / 2.))
            .bg(rgba(theme.panel_bg))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(design::SPACE_MD))
                    .text_size(px(design::TEXT_BODY))
                    .child(
                        svg()
                            .path(content.icon)
                            .size(px(18.))
                            .flex_none()
                            .text_color(rgb(icon_color)),
                    )
                    .when(named, |el| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(rgb(theme.text))
                                .truncate()
                                .child(content.label),
                        )
                    })
                    .children(inline.map(|track| track.flex_1().min_w_0()))
                    .when(!content.value.is_empty(), |el| {
                        el.child(
                            div()
                                // wide enough for 100%, so the level
                                // beside it keeps its length as the
                                // number changes
                                .min_w(px(36.))
                                .flex_none()
                                .flex()
                                .justify_end()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(icon_color))
                                .child(content.value),
                        )
                    }),
            )
            .children(below.map(|track| track.w_full()));

        let view = cx.weak_entity();
        let measured = crate::panel::MeasureHeight::new(card, move |content_height, window, cx| {
            let Some(view) = view.upgrade() else {
                return;
            };
            let mut resized = None;
            view.update(cx, |this, cx| {
                let new_height = content_height.clamp(40., 96.);
                if (this.height - new_height).abs() > 0.5 {
                    this.height = new_height;
                    cx.notify();
                    resized = Some(new_height);
                }
            });
            if let Some(height) = resized {
                window.resize(size(px(OSD_WIDTH), px(height)));
            }
        });

        div()
            .size_full()
            .flex()
            .child(div().w(px(OSD_WIDTH)).h(px(self.height)).child(measured))
    }
}

/// Centered under the bar's bottom edge: anchored to the top edge
/// only, since an unanchored axis centers the surface.
fn osd_window_options(edge: f32, position: crate::settings::BarPosition) -> WindowOptions {
    // the card hangs off the bar's inner face, horizontally centered
    let (anchor, margin) = match position {
        crate::settings::BarPosition::Top => (Anchor::TOP, (px(edge), px(0.), px(0.), px(0.))),
        crate::settings::BarPosition::Bottom => {
            (Anchor::BOTTOM, (px(0.), px(0.), px(edge), px(0.)))
        }
    };
    crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-shell-osd".into(),
        app_id: "kuma-shell-osd".into(),
        anchor,
        size: size(px(OSD_WIDTH), px(OSD_HEIGHT)),
        margin: Some(margin),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_rises_and_agreement_shows_nothing() {
        let quiet = OsdSnapshot {
            volume: Some(Volume {
                percent: 50,
                muted: false,
            }),
            ..Default::default()
        };
        let loud = OsdSnapshot {
            volume: Some(Volume {
                percent: 64,
                muted: false,
            }),
            ..Default::default()
        };
        let changes = content_for_change(quiet, loud.clone());
        assert_eq!(changes.len(), 1);
        let content = &changes[0];
        assert_eq!(content.label, "Volume");
        assert_eq!(content.value, "64%");
        // the poll that found nothing new shows nothing
        assert!(content_for_change(loud.clone(), loud).is_empty());
    }

    #[test]
    fn muted_volume_is_urgent_and_keeps_its_bar() {
        let content = volume_content(Volume {
            percent: 30,
            muted: true,
        });
        assert!(content.urgent);
        assert_eq!(content.value, "Muted");
        assert_eq!(content.percent, Some(30));
    }

    #[test]
    fn the_microphone_has_no_bar_but_names_its_state() {
        let muted = mic_content(Mic {
            muted: true,
            percent: 42,
        });
        assert_eq!(muted.value, "Muted");
        assert!(muted.urgent);
        assert_eq!(muted.percent, None);
        let on = mic_content(Mic {
            muted: false,
            percent: 42,
        });
        assert_eq!(on.value, "On");
        assert!(!on.urgent);
    }

    #[test]
    fn volume_outranks_brightness_when_both_move() {
        let before = OsdSnapshot {
            volume: Some(Volume {
                percent: 40,
                muted: false,
            }),
            brightness: Some(Brightness { percent: 70 }),
            ..Default::default()
        };
        let after = OsdSnapshot {
            volume: Some(Volume {
                percent: 50,
                muted: false,
            }),
            brightness: Some(Brightness { percent: 60 }),
            ..Default::default()
        };
        // one tick moved both channels: a card each, volume leading
        // (the commonest drumbeat takes the stage first), brightness
        // getting its own turn behind it
        let changes = content_for_change(before, after);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].label, "Volume");
        assert_eq!(changes[1].label, "Brightness");
    }

    #[test]
    fn a_ddc_percent_move_names_its_panel() {
        let panel = crate::ddc::DdcPanel {
            display: 1,
            model: "LG HDR 4K".to_string(),
            percent: Some(40),
            max: 100,
            error: None,
        };
        let before = OsdSnapshot {
            ddc: vec![panel.clone()],
            ..Default::default()
        };
        let after = OsdSnapshot {
            ddc: vec![crate::ddc::DdcPanel {
                percent: Some(60),
                ..panel
            }],
            ..Default::default()
        };
        let changes = content_for_change(before, after);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].label, "Brightness (LG HDR 4K)");
        assert!(changes[0].named, "the icon cannot say which monitor");
        assert_eq!(changes[0].value, "60%");
        assert_eq!(changes[0].percent, Some(60));

        // a panel arriving with no previous one is the probe finding
        // the world (the open-time detect), not a thing the user did
        let panel = crate::ddc::DdcPanel {
            display: 2,
            model: "Dell U2723QE".to_string(),
            percent: Some(35),
            max: 100,
            error: None,
        };
        let learned = OsdSnapshot {
            ddc: vec![panel],
            ..Default::default()
        };
        assert!(content_for_change(OsdSnapshot::default(), learned).is_empty());
    }

    #[test]
    fn dnd_and_profile_name_their_change_but_not_their_first_sighting() {
        // the startup fill: a value arriving with no previous one is
        // the poll finding the world, not the user pressing anything
        let fill = OsdSnapshot {
            profile: Some(PowerProfile::Balanced),
            dnd: Some(false),
            ..Default::default()
        };
        assert!(content_for_change(OsdSnapshot::default(), fill.clone()).is_empty());

        // the same startup fill for every polled field: a value arriving
        // with no previous one is the poll finding the world (a slow
        // first read, a device showing up late), not the user pressing
        // anything
        let learned = OsdSnapshot {
            volume: Some(Volume {
                percent: 64,
                muted: false,
            }),
            mic: Some(Mic {
                muted: false,
                percent: 42,
            }),
            brightness: Some(Brightness { percent: 80 }),
            ..Default::default()
        };
        assert!(content_for_change(OsdSnapshot::default(), learned).is_empty());

        // a real toggle names itself
        let on = OsdSnapshot {
            dnd: Some(true),
            ..fill.clone()
        };
        let content = &content_for_change(fill.clone(), on);
        assert_eq!(content.len(), 1);
        let content = &content[0];
        assert_eq!(content.label, "Do Not Disturb");
        assert_eq!(content.value, "On");
        assert!(content.urgent);

        let fast = OsdSnapshot {
            profile: Some(PowerProfile::Performance),
            ..fill.clone()
        };
        let content = &content_for_change(fill, fast);
        assert_eq!(content.len(), 1);
        let content = &content[0];
        assert_eq!(content.label, "Power Profile");
        assert_eq!(content.value, "Performance");
        assert!(content.urgent);
    }
}

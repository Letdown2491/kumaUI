use crate::keys::KeyTarget as _;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Context, Entity, FontWeight, MouseButton, ObjectFit, Render, RenderImage, SharedString, Window,
    canvas, div, img, prelude::*, px, relative, rgb, svg,
};
use kuma_platform::design;
use smol::channel::Sender;

use crate::controls::{TrackStash, track_stash};
use crate::media::{MediaAct, MediaPlayer};
use crate::panel_kit as kit;
use crate::sysmon::{Playback, SysMon};

/// How often the open panel asks where the track is: players do not
/// signal it. Paused too, since a seek in the app can move it.
const POSITION_POLL: Duration = Duration::from_secs(1);
/// How close to the end a click can land: players may take the very
/// end as a skip.
const SEEK_MARGIN: i64 = 1_000_000;
const ART_SIZE: f32 = 104.;

/// The media panel: the target player's track, art, position, and
/// buttons, and with several players open, the list to pick from.
pub struct MediaPanelView {
    geometry: crate::panel::PanelGeometry,
    sysmon: Entity<SysMon>,
    /// The track the position belongs to: owner, track id, title.
    shown: Option<(String, Option<String>, String)>,
    position: Option<i64>,
    art_url: Option<String>,
    art: Option<Arc<RenderImage>>,
    bar_bounds: TrackStash,
    /// Cuts the position poll's wait short. Closes with the view.
    wake: Sender<()>,
}

impl MediaPanelView {
    pub fn new(
        sysmon: Entity<SysMon>,
        _window: &mut Window,
        cx: &mut Context<Self>,
        geometry: crate::panel::PanelGeometry,
    ) -> Self {
        cx.observe(&sysmon, |this, _, cx| {
            this.sync(cx);
            cx.notify();
        })
        .detach();
        // img never drops the tile it painted (ADR-0016)
        cx.on_release(|this, cx| {
            if let Some(art) = this.art.take() {
                crate::imaging::release(&art, cx);
            }
        })
        .detach();

        let (wake, woken) = smol::channel::bounded(1);
        cx.spawn(async move |this, cx| {
            let mut bus = None;
            loop {
                let Ok(owner) =
                    this.read_with(cx, |this, cx| this.sysmon.read(cx).media_target.clone())
                else {
                    break;
                };
                if bus.is_none() {
                    bus = zbus::Connection::session().await.ok();
                }
                let position = match (&bus, &owner) {
                    (Some(bus), Some(owner)) => crate::media::position(bus, owner).await,
                    _ => None,
                };
                let alive = this.update(cx, |this, cx| {
                    // the target can change while its player answers
                    let current = this.sysmon.read(cx).media_target == owner;
                    if current && this.position != position {
                        this.position = position;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
                smol::future::or(
                    async {
                        let _ = woken.recv().await;
                    },
                    cx.background_executor().timer(POSITION_POLL),
                )
                .await;
            }
        })
        .detach();

        let mut this = Self {
            geometry,
            sysmon,
            shown: None,
            position: None,
            art_url: None,
            art: None,
            bar_bounds: track_stash(),
            wake,
        };
        this.sync(cx);
        this
    }

    /// Follow the target: a new track clears the position, and new art
    /// replaces the old.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let player = self.sysmon.read(cx).media_player();
        let shown = player.map(|player| {
            (
                player.owner.clone(),
                player.track.clone(),
                player.media.title.clone(),
            )
        });
        let url = player.and_then(|player| player.art.clone());
        if self.shown != shown {
            self.shown = shown;
            self.position = None;
            let _ = self.wake.try_send(());
        }
        if self.art_url == url {
            return;
        }
        self.art_url = url.clone();
        if let Some(art) = self.art.take() {
            crate::imaging::release(&art, cx);
        }
        let Some(url) = url else { return };
        cx.spawn(async move |this, cx| {
            let wanted = url.clone();
            let art = cx
                .background_spawn(async move { crate::media_art::load(&wanted) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // a later track's art may already be on its way
                if this.art_url.as_deref() == Some(url.as_str()) {
                    this.art = art;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn seek(&mut self, x: gpui::Pixels, cx: &mut Context<Self>) {
        let Some(player) = self.sysmon.read(cx).media_player() else {
            return;
        };
        let (Some(bounds), Some(length)) = (self.bar_bounds.get(), player.length) else {
            return;
        };
        if !player.can_seek || bounds.size.width <= px(0.) {
            return;
        }
        let to = seek_target((x - bounds.left()) / bounds.size.width, length);
        let (owner, track) = (player.owner.clone(), player.track.clone());
        self.position = Some(to);
        cx.notify();
        let wake = self.wake.clone();
        cx.spawn(async move |_, _| {
            if let Err(err) = crate::media::seek(owner, track, to).await {
                log::error!("media seek failed: {err:#}");
            }
            // either way, show where the player really is
            let _ = wake.try_send(());
        })
        .detach();
    }

    fn art(&self) -> gpui::Div {
        let theme = crate::theme::current();
        div()
            .size(px(ART_SIZE))
            .flex_none()
            .rounded(px(design::RADIUS_INNER))
            .overflow_hidden()
            .bg(rgb(theme.inset))
            .flex()
            .items_center()
            .justify_center()
            .map(|el| match &self.art {
                Some(art) => el.child(
                    img(art.clone())
                        .size(px(ART_SIZE))
                        .rounded(px(design::RADIUS_INNER))
                        .object_fit(ObjectFit::Cover),
                ),
                None => el.child(
                    svg()
                        .path("icons/media.svg")
                        .size(px(32.))
                        .text_color(rgb(theme.text_dim)),
                ),
            })
    }

    /// The bar and its two times, for a track that has both.
    fn progress(&self, player: &MediaPlayer, cx: &Context<Self>) -> Option<gpui::Div> {
        let theme = crate::theme::current();
        let length = player.length?;
        let position = self.position?.clamp(0, length);
        let bounds = self.bar_bounds.clone();
        let time = |at: i64| {
            div()
                .text_size(px(design::TEXT_SMALL))
                .text_color(rgb(theme.text_dim))
                .child(clock(at))
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    // taller than the line it draws, to be easy to hit
                    div()
                        .id("media-progress")
                        .relative()
                        .h(px(14.))
                        .flex()
                        .items_center()
                        .child(
                            canvas(move |area, _, _| bounds.set(Some(area)), |_, _, _, _| {})
                                .absolute()
                                .inset_0()
                                .size_full(),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(design::TRACK))
                                .rounded_full()
                                .overflow_hidden()
                                .bg(rgb(theme.surface))
                                .child(
                                    div()
                                        .h_full()
                                        .rounded_full()
                                        .w(relative(position as f32 / length as f32))
                                        .bg(rgb(theme.accent)),
                                ),
                        )
                        .when(player.can_seek, |el| {
                            el.cursor_pointer().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                                    this.seek(event.position.x, cx)
                                }),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(time(position))
                        .child(time(length)),
                ),
        )
    }

    fn control(
        &self,
        act: MediaAct,
        icon: &'static str,
        enabled: bool,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = crate::theme::current();
        let primary = act == MediaAct::PlayPause;
        let color = match (primary, enabled) {
            (true, _) => theme.accent_text,
            (false, true) => theme.text,
            (false, false) => theme.text_dim,
        };
        div()
            .id(SharedString::from(act.method()))
            .size(px(if primary { 48. } else { 44. }))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .when(primary, |el| el.bg(rgb(theme.accent)))
            .when(!enabled, |el| el.opacity(0.4))
            .when(enabled, |el| {
                el.key_stop()
                    .cursor_pointer()
                    .when(!primary, |el| el.hover(|el| el.bg(rgb(theme.surface))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sysmon
                            .update(cx, |sysmon, cx| sysmon.request_media(act, cx));
                    }))
            })
            .child(
                svg()
                    .path(icon)
                    .size(px(if primary { 22. } else { 18. }))
                    .text_color(rgb(color)),
            )
    }

    fn picker(&self, cx: &Context<Self>) -> Option<gpui::Div> {
        let theme = crate::theme::current();
        let sysmon = self.sysmon.read(cx);
        if sysmon.media_players.len() < 2 {
            return None;
        }
        let rows = sysmon.media_players.iter().map(|player| {
            let active = sysmon.media_target.as_ref() == Some(&player.owner);
            let owner = player.owner.clone();
            div()
                .id(SharedString::from(format!("player-{owner}")))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .rounded(px(design::RADIUS_CONTROL))
                .key_stop()
                .cursor_pointer()
                .bg(rgb(if active { theme.surface } else { theme.inset }))
                .hover(|el| el.bg(rgb(theme.surface)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sysmon.read(cx).pick_media_player(owner.clone());
                }))
                .child(
                    svg()
                        .path(if player.media.status == Playback::Playing {
                            "icons/play.svg"
                        } else {
                            "icons/pause.svg"
                        })
                        .size(px(12.))
                        .flex_none()
                        .text_color(rgb(if active { theme.accent } else { theme.text_dim })),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(design::TEXT_BODY))
                        .text_color(rgb(theme.text))
                        .child(player.media.player.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(theme.text_dim))
                        .truncate()
                        .child(player.media.title.clone()),
                )
                .when(active, |el| {
                    el.child(
                        svg()
                            .path("icons/check.svg")
                            .size(px(12.))
                            .flex_none()
                            .text_color(rgb(theme.accent)),
                    )
                })
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pt_3()
                .border_t_1()
                .border_color(rgb(theme.divider))
                .children(rows),
        )
    }

    fn now_playing(&self, player: &MediaPlayer, cx: &Context<Self>) -> gpui::Div {
        let theme = crate::theme::current();
        let playing = player.media.status == Playback::Playing;
        let title = if player.media.title.is_empty() {
            "Unknown track".to_string()
        } else {
            player.media.title.clone()
        };
        let line = |text: &str, size: f32, color: u32| {
            (!text.is_empty()).then(|| {
                div()
                    .text_size(px(size))
                    .text_color(rgb(color))
                    .truncate()
                    .child(text.to_string())
            })
        };
        div()
            .flex()
            .flex_col()
            .gap(px(design::SPACE_LG))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(design::SPACE_LG))
                    .child(self.art())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(design::TEXT_TITLE))
                                    .line_height(px(24.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme.text))
                                    .line_clamp(2)
                                    .child(title),
                            )
                            .children(line(&player.media.artist, design::TEXT_BODY, theme.text))
                            .children(line(&player.album, design::TEXT_BODY, theme.text_dim))
                            .children(line(
                                &player.media.player,
                                design::TEXT_SMALL,
                                theme.text_dim,
                            )),
                    ),
            )
            .children(self.progress(player, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .child(self.control(
                        MediaAct::Previous,
                        "icons/previous.svg",
                        player.can_previous,
                        cx,
                    ))
                    .child(self.control(
                        MediaAct::PlayPause,
                        if playing {
                            "icons/pause.svg"
                        } else {
                            "icons/play.svg"
                        },
                        player.can_play_pause,
                        cx,
                    ))
                    .child(self.control(MediaAct::Next, "icons/next.svg", player.can_next, cx)),
            )
    }
}

/// Where a click at this fraction of the bar goes.
fn seek_target(fraction: f32, length: i64) -> i64 {
    let to = (f64::from(fraction.clamp(0., 1.)) * length as f64) as i64;
    to.min(length - SEEK_MARGIN).max(0)
}

/// Microseconds as a track time: 3:07, or 1:02:09.
fn clock(micros: i64) -> String {
    let secs = micros.max(0) / 1_000_000;
    let (hours, minutes, secs) = (secs / 3600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

impl Render for MediaPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let player = self.sysmon.read(cx).media_player().cloned();
        let content = div()
            .flex()
            .flex_col()
            .p(px(design::SPACE_XL))
            .gap(px(design::SPACE_LG))
            .map(|el| match &player {
                Some(player) => el.child(self.now_playing(player, cx)),
                None => el.child(kit::empty_state(
                    "icons/media.svg",
                    "Nothing playing",
                    "Media players show up here when they open.",
                )),
            })
            .children(self.picker(cx));

        crate::panel::measured_chrome(
            self.geometry,
            content,
            |this| &mut this.geometry.height,
            window,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_like_track_times() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(187_900_000), "3:07");
        assert_eq!(clock(3_729_000_000), "1:02:09");
        assert_eq!(clock(-5), "0:00");
    }

    #[test]
    fn a_seek_stays_inside_the_track() {
        let length = 100_000_000;
        assert_eq!(seek_target(0.5, length), 50_000_000);
        assert_eq!(seek_target(-1., length), 0);
        // never the very end, which can skip
        assert_eq!(seek_target(1., length), 99_000_000);
        assert_eq!(seek_target(7., length), 99_000_000);
        // a clip shorter than the margin
        assert_eq!(seek_target(1., 500_000), 0);
    }
}

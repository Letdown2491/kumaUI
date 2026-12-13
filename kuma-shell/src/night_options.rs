//! The night light's page in quick settings: on or off, how warm, and
//! when.

use gpui::{
    Context, Entity, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    Render, Window, div, prelude::*, px, rgb,
};
use kuma_platform::design;

use crate::controls;
use crate::keys::KeyTarget as _;
use crate::panel_kit as kit;
use crate::schedule::{End, Schedule};
use crate::settings::{NIGHT_DEFAULT_WINDOW, Settings, parse_hhmm};

const COOLEST: u32 = 6500;
const WARMEST: u32 = 2500;
/// Temperatures move in steps of this.
const STEP: u32 = 100;

/// How far along the slider a temperature is: warmer is further.
fn percent_of(kelvin: u32) -> u8 {
    let warmth = COOLEST - kelvin.clamp(WARMEST, COOLEST);
    (warmth * 100 / (COOLEST - WARMEST)) as u8
}

fn kelvin_at(percent: u8) -> u32 {
    let warmth = u32::from(percent.min(100)) * (COOLEST - WARMEST) / 100;
    COOLEST - (warmth + STEP / 2) / STEP * STEP
}

pub struct NightOptions {
    settings: Entity<Settings>,
    on_back: kit::OnBack,
    open: Option<End>,
    /// The times from before Always was picked here, to go back to.
    last: Option<(String, String)>,
    track: controls::TrackStash,
    sliding: bool,
}

impl NightOptions {
    pub fn new(settings: Entity<Settings>, on_back: kit::OnBack, cx: &mut Context<Self>) -> Self {
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        // the panel can close in the middle of a slide
        cx.on_release(|this, cx| {
            if this.sliding {
                this.settings.update(cx, |settings, cx| {
                    let kelvin = settings.night_light.kelvin;
                    settings.set_night_light_kelvin(kelvin, cx);
                });
            }
        })
        .detach();
        Self {
            settings,
            on_back,
            open: None,
            last: None,
            track: controls::track_stash(),
            sliding: false,
        }
    }

    /// Show the temperature under the pointer. It is saved on release.
    fn slide(&self, x: Pixels, cx: &mut Context<Self>) {
        if let Some(percent) = self
            .track
            .get()
            .and_then(|track| controls::value_at(x, track))
        {
            self.settings.update(cx, |settings, cx| {
                settings.preview_night_light_kelvin(kelvin_at(percent), cx);
            });
        }
    }

    fn stop_sliding(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.sliding) {
            self.settings.update(cx, |settings, cx| {
                let kelvin = settings.night_light.kelvin;
                settings.set_night_light_kelvin(kelvin, cx);
            });
        }
    }

    fn set_scheduled(&mut self, scheduled: bool, cx: &mut Context<Self>) {
        self.open = None;
        let night = &self.settings.read(cx).night_light;
        let current = night.window_start.clone().zip(night.window_end.clone());
        if scheduled == current.is_some() {
            cx.notify();
            return;
        }
        let next = if scheduled { self.last.clone() } else { None };
        self.last = current.or(self.last.take());
        self.settings.update(cx, |settings, cx| match next {
            Some((from, to)) => settings.set_night_light_window(Some(from), Some(to), cx),
            None => settings.set_night_light_scheduled(scheduled, cx),
        });
    }
}

impl Render for NightOptions {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::current();
        let settings = self.settings.read(cx);
        let night = settings.night_light.clone();
        let twelve_hour = settings.clock.twelve_hour;
        let window = night.window_start.zip(night.window_end);
        let scheduled = window.is_some();
        let times = window.map(|(from, to)| {
            let time = |text: &str, default: &str| {
                parse_hhmm(text)
                    .or_else(|| parse_hhmm(default))
                    .unwrap_or_default()
            };
            Schedule {
                id: "night",
                from: time(&from, NIGHT_DEFAULT_WINDOW.0),
                to: time(&to, NIGHT_DEFAULT_WINDOW.1),
                open: self.open,
                minutes: true,
                twelve_hour,
            }
            .render(
                cx,
                |this: &mut Self, open, cx| {
                    this.open = open;
                    cx.notify();
                },
                // stays open: there is an hour and a minute to pick
                move |this, end, (hour, minute), cx| {
                    let picked = format!("{hour:02}:{minute:02}");
                    let (from, to) = match end {
                        End::From => (picked, to.clone()),
                        End::To => (from.clone(), picked),
                    };
                    this.settings.update(cx, |settings, cx| {
                        settings.set_night_light_window(Some(from), Some(to), cx);
                    });
                },
            )
        });
        let warmth = kit::card("night-warmth")
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(theme.text))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Color temperature"),
                    )
                    .child(format!("{}K", night.kelvin)),
            )
            .child(
                // taller than the track it holds, so it is easy to grab
                div()
                    .id("night-slider")
                    .key_stop()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if let Some(way) = crate::keys::slide(&event.keystroke) {
                            this.settings.update(cx, |settings, cx| {
                                // warmer, to the right, is fewer
                                let kelvin = settings.night_light.kelvin;
                                let kelvin = kelvin.saturating_add_signed(-100 * way);
                                settings.set_night_light_kelvin(kelvin, cx);
                            });
                            cx.stop_propagation();
                        }
                    }))
                    .rounded(px(design::RADIUS_CONTROL))
                    .px(px(design::SPACE_SM))
                    .flex()
                    .items_center()
                    .h(px(28.))
                    .cursor_pointer()
                    .child(controls::slider_track_on(
                        theme.inset,
                        percent_of(night.kelvin),
                        self.track.clone(),
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.sliding = true;
                            this.slide(event.position.x, cx);
                        }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(theme.text_dim))
                    .child("Cooler")
                    .child("Warmer"),
            );
        let schedule = kit::card("night-schedule")
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(design::SPACE_SM))
                    .child(kit::card_title("Schedule"))
                    .child({
                        let view = cx.entity();
                        controls::segmented(
                            "night-when",
                            ["Always", "Set times"],
                            usize::from(scheduled),
                            None,
                            move |index, _, cx| {
                                view.update(cx, |this, cx| this.set_scheduled(index == 1, cx));
                            },
                        )
                    }),
            )
            .children(times);
        div()
            .flex()
            .flex_col()
            .p(px(design::SPACE_XL))
            .gap(px(design::SPACE_LG))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if !this.sliding {
                    return;
                }
                if event.pressed_button == Some(MouseButton::Left) {
                    this.slide(event.position.x, cx);
                } else {
                    // released outside the panel, where it is not heard
                    this.stop_sliding(cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.stop_sliding(cx)),
            )
            .child(kit::back_header("Night light", self.on_back.clone()).child(
                controls::header_switch(
                    "night-light-toggle",
                    night.enabled,
                    cx.listener(|this, _, _, cx| {
                        this.settings.update(cx, |settings, cx| {
                            let on = !settings.night_light.enabled;
                            settings.set_night_light_enabled(on, cx);
                        });
                    }),
                ),
            ))
            .child(warmth)
            .child(schedule)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slider_covers_every_temperature() {
        assert_eq!((percent_of(6500), percent_of(2500)), (0, 100));
        assert_eq!((kelvin_at(0), kelvin_at(100)), (6500, 2500));
        // out of range stays on the track
        assert_eq!((percent_of(9000), percent_of(1000)), (0, 100));
        // the old choices that are on a step stay put
        for kelvin in [6500, 5000, 4000, 3400, 2700, 2500] {
            assert_eq!(kelvin_at(percent_of(kelvin)), kelvin, "{kelvin}");
        }
    }
}

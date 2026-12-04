use kuma_platform::design;
use std::collections::HashMap;

use gpui::{
    Context, Entity, KeyDownEvent, ObjectFit, Pixels, Render, TextAlign, Window, div, img, prelude::*, px, rgb,
    rgba,
};

use crate::controls::{self, TrackStash};
use crate::keys::KeyTarget as _;
use crate::imaging::IconImage;
use crate::panel_kit as kit;
use crate::sysmon::{Stream, SysMon};

/// Slider-row icons decode at twice the painted size for hidpi screens.
const ICON_RESOLVE_SIZE: u32 = 48;

/// One widget, one control: the mini panel a value widget opens under
/// itself. Volume adds a mute toggle; the microphone is the capture
/// gain plus its mute; brightness is just its slider.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SliderKind {
    Volume,
    Brightness,
    Mic,
}

impl SliderKind {
    fn title(self) -> &'static str {
        match self {
            SliderKind::Volume => "Volume",
            SliderKind::Brightness => "Brightness",
            SliderKind::Mic => "Microphone",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            SliderKind::Volume => "icons/volume.svg",
            SliderKind::Brightness => "icons/brightness.svg",
            SliderKind::Mic => "icons/mic.svg",
        }
    }

    fn percent(self, sysmon: &SysMon) -> Option<u8> {
        match self {
            SliderKind::Volume => sysmon.volume.map(|volume| volume.percent),
            SliderKind::Brightness => sysmon.brightness.map(|b| b.percent),
            SliderKind::Mic => sysmon.mic.map(|mic| mic.percent),
        }
    }
}

pub struct SliderPanelView {
    geometry: crate::panel::PanelGeometry,
    sysmon: Entity<SysMon>,
    kind: SliderKind,
    /// The track's bounds stash, live while the pointer drags the slider.
    dragging: Option<TrackStash>,
    /// The volume panel's per-stream drag: the stream id plus its
    /// track's bounds stash. One pointer drags at a time.
    stream_drag: Option<(u32, TrackStash)>,
    /// The brightness panel's per-DDC-panel drag: the display number
    /// plus its track's bounds stash. One pointer drags at a time.
    ddc_drag: Option<(u8, TrackStash)>,
    /// The volume panel's icon shelf: decoded desktop icons keyed by
    /// the desktop file's icon name, matched to streams at render time.
    app_icons: HashMap<String, Option<IconImage>>,
    /// The desktop app list the shelf was built from.
    apps: Vec<crate::launcher::AppEntry>,
}

impl SliderPanelView {
    pub fn new(
        kind: SliderKind,
        sysmon: Entity<SysMon>,
        _window: &mut Window,
        cx: &mut Context<Self>,
        geometry: crate::panel::PanelGeometry,
    ) -> Self {
        cx.observe(&sysmon, |_, _, cx| cx.notify()).detach();
        if kind == SliderKind::Volume {
            sysmon.update(cx, |sysmon, cx| sysmon.scan_streams_now(cx));
        }
        // the brightness panel probes the DDC panels on every open
        // (the streams scan's shape): a monitor plugged in since the
        // last open appears, one that stopped answering drops, and
        // the shell pays one background detect per open, never a
        // poll's worth
        if kind == SliderKind::Brightness {
            sysmon.update(cx, |sysmon, cx| sysmon.probe_ddc(cx));
        }
        let mut this = Self {
            geometry,
            sysmon,
            kind,
            dragging: None,
            stream_drag: None,
            ddc_drag: None,
            app_icons: HashMap::new(),
            apps: Vec::new(),
        };
        if kind == SliderKind::Volume {
            this.build_app_icons(cx);
        }
        this
    }

    /// The stream rows' icons: one background pass resolves every
    /// desktop file's icon through the image registry (stable Arcs, one
    /// atlas tile per icon, shared with the dock's) once per panel
    /// open; matching a stream to its app stays a cheap lookup after that.
    fn build_app_icons(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let apps = cx
                .background_spawn(async move { crate::launcher::load_apps() })
                .await;
            let mut icons: HashMap<String, Option<IconImage>> = HashMap::new();
            for app in &apps {
                if app.icon.is_empty() || icons.contains_key(&app.icon) {
                    continue;
                }
                icons.insert(
                    app.icon.clone(),
                    crate::imaging::resolve(&app.icon, ICON_RESOLVE_SIZE)
                        .map(|shared| shared.clone_shared()),
                );
            }
            let _ = this.update(cx, |this, cx| {
                this.apps = apps;
                this.app_icons = icons;
                cx.notify();
            });
        })
        .detach();
    }

    /// The icon for one stream: the client binary (then the reported
    /// name) matched against the desktop files, falling back to the
    /// generic volume glyph when nothing fits.
    fn stream_icon(&self, stream: &Stream) -> Option<IconImage> {
        let binary = stream.binary.to_lowercase();
        let name = stream.name.to_lowercase();
        let app = self.apps.iter().find(|app| {
            app.exec.split_whitespace().next().map(|token| token.to_lowercase())
                == Some(binary.clone())
                || app.name.to_lowercase() == binary
                || app.name.to_lowercase() == name
        })?;
        self.app_icons.get(&app.icon).cloned().flatten()
    }

    fn on_drag(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(percent) = self
            .dragging
            .as_ref()
            .and_then(|stash| stash.get())
            .and_then(|bounds| controls::value_at(x, bounds))
        else {
            return;
        };
        self.sysmon.update(cx, |sysmon, cx| match self.kind {
            SliderKind::Volume => sysmon.request_set_volume(percent, cx),
            SliderKind::Brightness => sysmon.request_set_brightness(percent, cx),
            SliderKind::Mic => sysmon.request_set_mic_volume(percent, cx),
        });
    }

    /// A stream row's drag: same shape as the master slider's, but the
    /// request names the stream. A stream that vanishes mid-drag just
    /// leaves the writes pointing at a dead id: wpctl refuses them,
    /// the error logs, and the mouse-up clears the drag.
    fn on_stream_drag(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some((id, stash)) = self.stream_drag.as_ref() else {
            return;
        };
        let Some(percent) = stash.get().and_then(|bounds| controls::value_at(x, bounds)) else {
            return;
        };
        let id = *id;
        self.sysmon
            .update(cx, |sysmon, cx| sysmon.request_set_stream_volume(id, percent, cx));
    }

    /// A DDC row's drag: same shape again, the request naming the
    /// display. The optimistic write lives in sysmon; a monitor that
    /// refuses mid-drag rolls back and shows its error line.
    fn on_ddc_drag(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some((display, stash)) = self.ddc_drag.as_ref() else {
            return;
        };
        let Some(percent) = stash.get().and_then(|bounds| controls::value_at(x, bounds)) else {
            return;
        };
        let display = *display;
        self.sysmon.update(cx, |sysmon, cx| {
            sysmon.request_set_ddc_brightness(display, percent, cx)
        });
    }
}

impl Render for SliderPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sysmon = self.sysmon.read(cx);
        let volume = sysmon.volume;
        let percent = self.kind.percent(sysmon);
        let muted = match self.kind {
            SliderKind::Volume => volume.is_some_and(|volume| volume.muted),
            SliderKind::Mic => sysmon.mic.is_some_and(|mic| mic.muted),
            SliderKind::Brightness => false,
        };

        let stash = controls::track_stash();
        let kind = self.kind;

        let content = div()
            .flex()
            .flex_col()
            .pt(px(10.))
            .px(px(16.))
            .pb(px(12.))
            .gap_2()
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if this.dragging.is_some() {
                    this.on_drag(event.position.x, cx);
                } else if this.stream_drag.is_some() {
                    this.on_stream_drag(event.position.x, cx);
                } else if this.ddc_drag.is_some() {
                    this.on_ddc_drag(event.position.x, cx);
                }
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.dragging = None;
                    this.stream_drag = None;
                    this.ddc_drag = None;
                }),
            )
            .child(kit::pane_header(self.kind.title()))
            .children(percent.map(|percent| {
                controls::slider_row(
                    kind.icon(),
                    if muted && kind != SliderKind::Brightness {
                        crate::theme::URGENT
                    } else {
                        crate::theme::current().text
                    },
                    percent,
                    controls::slider_track(percent, stash.clone()),
                )
                .key_stop()
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    let Some(percent) = nudged(percent, event) else {
                        return;
                    };
                    cx.stop_propagation();
                    this.sysmon.update(cx, |sysmon, cx| match kind {
                        SliderKind::Volume => sysmon.request_set_volume(percent, cx),
                        SliderKind::Brightness => sysmon.request_set_brightness(percent, cx),
                        SliderKind::Mic => sysmon.request_set_mic_volume(percent, cx),
                    });
                }))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                        this.dragging = Some(stash.clone());
                        if let Some(percent) = stash
                            .get()
                            .and_then(|bounds| controls::value_at(event.position.x, bounds))
                        {
                            this.sysmon.update(cx, |sysmon, cx| match kind {
                                SliderKind::Volume => sysmon.request_set_volume(percent, cx),
                                SliderKind::Brightness => {
                                    sysmon.request_set_brightness(percent, cx)
                                }
                                SliderKind::Mic => sysmon.request_set_mic_volume(percent, cx),
                            });
                        }
                    }),
                )
            }))
            .when(percent.is_some() && kind != SliderKind::Brightness, |el| {
                let muted_icon = match kind {
                    SliderKind::Volume => "icons/volume.svg",
                    _ => "icons/mic.svg",
                };
                el.child(kit::button(
                    "mute-toggle",
                    if muted { "Unmute" } else { "Mute" },
                    Some(if muted { "icons/x.svg" } else { muted_icon }),
                    kit::ButtonVariant::Ghost,
                    cx.listener(|this, _, _, cx| match this.kind {
                        SliderKind::Volume => {
                            this.sysmon
                                .update(cx, |sysmon, cx| sysmon.request_mute_toggle(cx));
                        }
                        SliderKind::Mic => {
                            this.sysmon
                                .update(cx, |sysmon, cx| sysmon.request_mic_toggle(cx));
                        }
                        SliderKind::Brightness => {}
                    }),
                ))
            });

        // the DDC rows: one per external panel that answered the
        // open-time probe, under a divider. A row with no reading
        // shows its honest error line instead of a dead slider; the
        // panels ride their own queue, so a slow monitor never
        // stands between a volume press and its write.
        let ddc = sysmon.ddc.clone();
        let content = content.when(
            kind == SliderKind::Brightness && !ddc.is_empty(),
            |el| {
                el.child(div().mt_1().h(px(1.)).w_full().bg(rgba(crate::theme::current().divider_soft)))
                    .children(ddc.iter().map(|panel| {
                        let stash = controls::track_stash();
                        let display = panel.display;
                        div()
                            .id(gpui::SharedString::from(format!("ddc-{display}")))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .py_1()
                            .child(
                                div()
                                    .id(gpui::SharedString::from(format!("ddc-slider-{display}")))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        gpui::svg()
                                            .path("icons/brightness.svg")
                                            .size(px(16.))
                                            .text_color(rgb(crate::theme::current().text)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(design::TEXT_BODY))
                                            .text_color(rgb(crate::theme::current().text))
                                            .truncate()
                                            .child(panel.model.clone()),
                                    )
                                    .when_some(panel.percent, |el, percent| {
                                        el.child(controls::slider_track(
                                            percent,
                                            stash.clone(),
                                        ))
                                        .child(
                                            div()
                                                .w(px(32.))
                                                .text_size(px(design::TEXT_SMALL))
                                                .text_color(rgb(
                                                    crate::theme::current().text_dim,
                                                ))
                                                .text_align(TextAlign::Right)
                                                .child(format!("{percent}%")),
                                        )
                                    })
                                    .when_some(panel.percent, |el, percent| {
                                        el.key_stop()
                                            .on_key_down(cx.listener(
                                                move |this, event: &KeyDownEvent, _, cx| {
                                                    let Some(percent) = nudged(percent, event) else {
                                                        return;
                                                    };
                                                    cx.stop_propagation();
                                                    this.sysmon.update(cx, |sysmon, cx| {
                                                        sysmon.request_set_ddc_brightness(display, percent, cx)
                                                    });
                                                },
                                            ))
                                    })
                                    .when_none(&panel.percent, |el| {
                                        el.child(
                                            div()
                                                .text_size(px(design::TEXT_SMALL))
                                                .text_color(rgb(
                                                    crate::theme::current().text_dim,
                                                ))
                                                .child("no reading"),
                                        )
                                    })
                                    .on_mouse_down(
                                        gpui::MouseButton::Left,
                                        cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                            this.ddc_drag = Some((display, stash.clone()));
                                            if let Some(percent) = stash.get().and_then(|bounds| {
                                                controls::value_at(event.position.x, bounds)
                                            }) {
                                                this.sysmon.update(cx, |sysmon, cx| {
                                                    sysmon.request_set_ddc_brightness(
                                                        display, percent, cx,
                                                    )
                                                });
                                            }
                                        }),
                                    ),
                            )
                            .when_some(panel.error.clone(), |el, error| {
                                el.child(
                                    div()
                                        .text_size(px(design::TEXT_SMALL))
                                        .text_color(rgb(crate::theme::URGENT))
                                        .child(error),
                                )
                            })
                    }))
            },
        );

        // the per-app rows: one per playback stream, under a divider.
        // The scan rides only while the panel is open, so this reads
        // whatever the last poll caught.
        let content = content.when(kind == SliderKind::Volume, |el| {
            let streams = sysmon.streams.clone();
            el.child(div().mt_1().h(px(1.)).w_full().bg(rgba(crate::theme::current().divider_soft)))
                .children(if streams.is_empty() {
                    vec![div()
                        .id("no-streams")
                        .py_1()
                        .text_size(px(design::TEXT_SMALL))
                        .text_color(rgb(crate::theme::current().text_dim))
                        .child("No apps playing")]
                } else {
                    streams
                        .iter()
                        .map(|stream| {
                            let stash = controls::track_stash();
                            let id = stream.id;
                            let stream_percent = stream.percent;
                            let icon = self.stream_icon(stream);
                            let label = if stream.name.is_empty()
                                || stream.name == stream.binary
                            {
                                stream.binary.clone()
                            } else {
                                format!("{} ({})", stream.name, stream.binary)
                            };
                            div()
                                .id(gpui::SharedString::from(format!("stream-{id}")))
                                .flex()
                                .items_center()
                                .gap_2()
                                .py_1()
                                .child(
                                    div()
                                        .size(px(18.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .overflow_hidden()
                                        .when_some(icon.clone(), |el, icon| match icon {
                                            IconImage::Raster(raster) => el.child(
                                                img(gpui::ImageSource::Render(raster))
                                                    .object_fit(ObjectFit::Cover)
                                                    .size_full(),
                                            ),
                                            IconImage::Svg(bytes) => el.child(
                                                gpui::svg()
                                                    .data(&bytes)
                                                    .size(px(16.))
                                                    .text_color(rgb(crate::theme::current().text)),
                                            ),
                                        })
                                        .when_none(&icon, |el| {
                                            el.child(
                                                gpui::svg()
                                                    .path("icons/volume.svg")
                                                    .size(px(14.))
                                                    .text_color(rgb(crate::theme::current().text_dim)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(design::TEXT_BODY))
                                        .text_color(rgb(crate::theme::current().text))
                                        .truncate()
                                        .child(label),
                                )
                                .child(controls::slider_track(stream.percent, stash.clone()))
                                .child(
                                    div()
                                        .w(px(32.))
                                        .text_size(px(design::TEXT_SMALL))
                                        .text_color(rgb(crate::theme::current().text_dim))
                                        .text_align(TextAlign::Right)
                                        .child(format!("{}%", stream.percent)),
                                )
                                .child(kit::icon_button(
                                    gpui::SharedString::from(format!("stream-mute-{id}")),
                                    if stream.muted {
                                        "icons/x.svg"
                                    } else {
                                        "icons/volume.svg"
                                    },
                                    kit::ButtonVariant::Ghost,
                                    cx.listener(move |this, _, _, cx| {
                                        this.sysmon.update(cx, |sysmon, cx| {
                                            sysmon.request_stream_mute_toggle(id, cx)
                                        });
                                    }),
                                ))
                                .key_stop()
                                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                                    let Some(percent) = nudged(stream_percent, event) else {
                                        return;
                                    };
                                    cx.stop_propagation();
                                    this.sysmon.update(cx, |sysmon, cx| {
                                        sysmon.request_set_stream_volume(id, percent, cx)
                                    });
                                }))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                        this.stream_drag = Some((id, stash.clone()));
                                        if let Some(percent) = stash
                                            .get()
                                            .and_then(|bounds| {
                                                controls::value_at(event.position.x, bounds)
                                            })
                                        {
                                            this.sysmon.update(cx, |sysmon, cx| {
                                                sysmon.request_set_stream_volume(
                                                    id, percent, cx,
                                                )
                                            });
                                        }
                                    }),
                                )
                        })
                        .collect::<Vec<_>>()
                })
        });

        crate::panel::measured_chrome(
            self.geometry,
            content,
            |this| &mut this.geometry.height,
            window,
            cx,
        )
    }
}

/// Where Left or Right moves a slider at `percent`: by 5, within 0 to 100.
/// None for any other key, which goes on to the panel.
fn nudged(percent: u8, event: &KeyDownEvent) -> Option<u8> {
    let way = crate::keys::slide(&event.keystroke)?;
    Some((i32::from(percent) + 5 * way).clamp(0, 100) as u8)
}

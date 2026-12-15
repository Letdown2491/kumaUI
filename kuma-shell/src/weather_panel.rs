//! The weather panel: the weather where you are, and choosing where
//! that is.

use crate::keys::KeyTarget as _;
use std::rc::Rc;

use gpui::{
    App, ClickEvent, Context, Entity, FocusHandle, FontWeight, KeyDownEvent, Render, SharedString,
    Task, Window, div, prelude::*, px, rgb, svg,
};
use kuma_platform::design;

use crate::controls;
use crate::panel_kit as kit;
use crate::settings::Settings;
use crate::weather::{Current, Place, WeatherState, find_places};

/// The field, its button, and the header's.
const TARGET: f32 = 44.;

enum Search {
    Idle,
    /// Dropping the task drops its answer, so only the newest search's
    /// answer shows.
    Working {
        _task: Task<()>,
    },
    Found(Vec<Place>),
    Failed,
}

pub struct WeatherPanelView {
    geometry: crate::panel::PanelGeometry,
    weather: Entity<WeatherState>,
    settings: Entity<Settings>,
    focus: FocusHandle,
    /// Choosing a place or the units, over the weather.
    changing: bool,
    text: String,
    /// All of the text is selected (Ctrl+A): the next key replaces it.
    text_selected: bool,
    /// What an input method is composing after the text (#210).
    composing: Option<String>,
    search: Search,
}

impl WeatherPanelView {
    pub fn new(
        weather: Entity<WeatherState>,
        settings: Entity<Settings>,
        window: &mut Window,
        cx: &mut Context<Self>,
        geometry: crate::panel::PanelGeometry,
    ) -> Self {
        cx.observe(&weather, |_, _, cx| cx.notify()).detach();
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        let focus = cx.focus_handle();
        // ready to type into when there is no place yet
        focus.focus(window, cx);
        Self {
            geometry,
            weather,
            settings,
            focus,
            changing: false,
            text: String::new(),
            text_selected: false,
            composing: None,
            search: Search::Idle,
        }
    }

    fn set_changing(&mut self, changing: bool, cx: &mut Context<Self>) {
        self.changing = changing;
        self.search = Search::Idle;
        self.text_selected = false;
        self.text = if changing {
            self.settings.read(cx).weather.query.clone()
        } else {
            String::new()
        };
        cx.notify();
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let query = self.text.trim().to_string();
        if query.is_empty() || matches!(self.search, Search::Working { .. }) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { find_places(&query) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.search = match found {
                    Ok(places) => Search::Found(places),
                    Err(err) => {
                        log::info!("place search failed: {err:#}");
                        Search::Failed
                    }
                };
                cx.notify();
            });
        });
        self.search = Search::Working { _task: task };
        cx.notify();
    }

    /// The place Enter takes: the one found, when it is the only one.
    fn only_match(&self) -> Option<&Place> {
        match &self.search {
            Search::Found(places) if places.len() == 1 => places.first(),
            _ => None,
        }
    }

    fn choose(&mut self, place: Place, cx: &mut Context<Self>) {
        let query = self.text.trim().to_string();
        self.settings.update(cx, |settings, cx| {
            settings.set_weather_location(query, Some(place.location), cx);
        });
        self.set_changing(false, cx);
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.typing(cx) {
            return;
        }
        // any key drops a selection; only typing::edit keeps or makes one
        let mut text_selected = std::mem::take(&mut self.text_selected);
        if text_selected {
            cx.notify();
            // Escape only drops the selection, leaving the text
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                return;
            }
        }
        match event.keystroke.key.as_str() {
            "enter" => match self.only_match().cloned() {
                Some(place) => self.choose(place, cx),
                None => self.find(cx),
            },
            // back to the weather, rather than closing the panel
            "escape" if self.changing => {
                self.set_changing(false, cx);
                cx.stop_propagation();
            }
            _ => {
                let edited =
                    crate::typing::edit(&mut self.text, &mut text_selected, &event.keystroke, cx);
                self.text_selected = text_selected;
                if edited {
                    // typed here, so gpui doesn't type it again through
                    // the input method's handler
                    cx.stop_propagation();
                    // what was found was for other text
                    self.search = Search::Idle;
                    cx.notify();
                }
            }
        }
    }

    /// Whether the place field is showing, and so takes typing.
    fn typing(&self, cx: &App) -> bool {
        self.changing || self.settings.read(cx).weather.resolved.is_none()
    }

    fn search_field(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = crate::theme::current();
        let focused = self.focus.is_focused(window);
        // a long search shows its end, where the typing is
        let long = kit::text_width(&self.text, design::TEXT_BODY, window) > 200.;
        let field = div()
            .id("weather-field")
            .flex_1()
            .min_w_0()
            .h(px(TARGET))
            .px(px(design::SPACE_MD))
            .flex()
            .items_center()
            .overflow_hidden()
            .when(long, |el| el.justify_end())
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(theme.inset))
            .border_2()
            .border_color(rgb(if focused { theme.accent } else { theme.divider }))
            .cursor_text()
            .text_size(px(design::TEXT_BODY))
            .text_color(rgb(theme.text))
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus.focus(window, cx);
                cx.notify();
            }))
            .relative()
            .child(kuma_platform::ime::anchor(cx.entity(), self.focus.clone()))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .child(crate::typing::text(self.text.clone(), self.text_selected)),
            )
            .when_some(self.composing.clone(), |el, composing| {
                el.child(crate::typing::composing(composing))
            })
            .when(focused, |el| {
                el.child(div().flex_none().w(px(1.)).h(px(18.)).bg(rgb(theme.accent)))
            })
            .when(self.text.is_empty() && self.composing.is_none(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_color(rgb(theme.text_dim))
                        .child("City or postal code"),
                )
            });
        let button = div()
            .id("weather-search")
            .flex_none()
            .h(px(TARGET))
            .px(px(design::SPACE_LG))
            .flex()
            .items_center()
            .gap(px(design::SPACE_SM))
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(theme.accent))
            .text_size(px(design::TEXT_BODY))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(theme.accent_text))
            .key_stop()
            .cursor_pointer()
            .child(
                svg()
                    .path("icons/search.svg")
                    .size(px(16.))
                    .flex_none()
                    .text_color(rgb(theme.accent_text)),
            )
            .child("Search")
            .on_click(cx.listener(|this, _, _, cx| this.find(cx)));
        div()
            .flex()
            .gap(px(design::SPACE_SM))
            .child(field)
            .child(button)
    }

    /// Under the field: the units, or how the search went.
    fn under_field(&self, fahrenheit: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = crate::theme::current();
        let say = |text: &'static str| {
            div()
                .text_size(px(design::TEXT_BODY))
                .text_color(rgb(theme.text))
                .child(text)
                .into_any_element()
        };
        match &self.search {
            Search::Idle => {
                let settings = self.settings.clone();
                kit::setting_row(
                    "Units",
                    controls::segmented(
                        "weather-units",
                        ["°F", "°C"],
                        usize::from(!fahrenheit),
                        None,
                        move |index, _, cx| {
                            settings.update(cx, |settings, cx| {
                                settings.set_weather_fahrenheit(index == 0, cx);
                            });
                        },
                    ),
                )
                .into_any_element()
            }
            Search::Working { .. } => say("Searching…"),
            Search::Failed => say("Couldn't search. Check your connection and try again."),
            Search::Found(places) if places.is_empty() => {
                say("No places found. Check the spelling, or add the state or country.")
            }
            Search::Found(places) => div()
                .flex()
                .flex_col()
                .p(px(design::SPACE_XS))
                .rounded(px(design::RADIUS_INNER))
                .bg(rgb(theme.surface))
                .children(places.iter().enumerate().map(|(index, place)| {
                    let chosen = place.clone();
                    div()
                        .id(SharedString::from(format!("place-{index}")))
                        .h(px(52.))
                        .px(px(design::SPACE_MD))
                        .flex()
                        .items_center()
                        .gap(px(design::SPACE_MD))
                        .rounded(px(design::RADIUS_CONTROL))
                        .key_stop()
                        .cursor_pointer()
                        .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
                        .child(pin_icon())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(design::TEXT_BODY))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(theme.text))
                                        .truncate()
                                        .child(place.location.label.clone()),
                                )
                                .when(!place.detail.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(design::TEXT_SMALL))
                                            .text_color(rgb(theme.text_dim))
                                            .truncate()
                                            .child(place.detail.clone()),
                                    )
                                }),
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.choose(chosen.clone(), cx)),
                        )
                }))
                .into_any_element(),
        }
    }

    fn header(&self, label: String, cx: &mut Context<Self>) -> gpui::Div {
        let theme = crate::theme::current();
        div()
            .flex()
            .items_center()
            .gap(px(design::SPACE_SM))
            .child(pin_icon())
            .child(div().flex_1().min_w_0().child(kit::pane_header(&label)))
            .child(
                div()
                    .id("weather-change")
                    .size(px(TARGET))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(design::RADIUS_INNER))
                    .bg(rgb(theme.surface))
                    .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
                    .key_stop()
                    .cursor_pointer()
                    .tooltip(kit::text_tooltip("Change location or units".into()))
                    .child(
                        svg()
                            .path("icons/pencil.svg")
                            .size(px(16.))
                            .text_color(rgb(theme.text)),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.set_changing(true, cx);
                    })),
            )
    }

    fn current_block(&self, current: &Current, fahrenheit: bool, stale: bool) -> gpui::Div {
        let theme = crate::theme::current();
        let (condition, icon) = WeatherState::condition(current.code);
        let (color, icon_color) = if stale {
            (theme.text_dim, theme.text_dim)
        } else {
            (theme.text, theme.accent)
        };
        let temp = |celsius| WeatherState::format_temp(fahrenheit, celsius);
        div()
            .p(px(design::SPACE_LG))
            .flex()
            .items_center()
            .gap(px(design::SPACE_LG))
            .rounded(px(design::RADIUS_INNER))
            .bg(rgb(theme.surface))
            .text_size(px(design::TEXT_BODY))
            .text_color(rgb(color))
            .child(
                svg()
                    .path(icon)
                    .size(px(48.))
                    .flex_none()
                    .text_color(rgb(icon_color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(32.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(temp(current.temp_c)),
                    )
                    .child(format!("{condition}, feels like {}", temp(current.feels_c))),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(design::SPACE_XS))
                    .child(format!("{} / {}", temp(current.hi_c), temp(current.lo_c)))
                    .child(
                        div()
                            .text_size(px(design::TEXT_SMALL))
                            .text_color(rgb(theme.text_dim))
                            .child(format!(
                                "Wind {}",
                                WeatherState::format_wind(fahrenheit, current.wind_kph)
                            )),
                    )
                    .when(stale, |el| el.child("Out of date")),
            )
    }

    fn forecast_strip(
        &self,
        forecast: &[crate::weather::ForecastDay],
        fahrenheit: bool,
        stale: bool,
    ) -> gpui::Div {
        let color = if stale {
            crate::theme::current().text_dim
        } else {
            crate::theme::current().text
        };
        div()
            .flex()
            .gap(px(design::SPACE_SM))
            .children(forecast.iter().enumerate().map(|(index, day)| {
                let (_, icon) = WeatherState::condition(day.code);
                let name = if index == 0 {
                    "Today".to_string()
                } else {
                    day.day.clone()
                };
                div()
                    .id(SharedString::from(format!("forecast-{index}")))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .flex_1()
                    .py(px(10.))
                    .rounded(px(design::RADIUS_INNER))
                    .bg(rgb(crate::theme::current().surface))
                    .child(
                        div()
                            .text_size(px(design::TEXT_SMALL))
                            .text_color(rgb(crate::theme::current().text_dim))
                            .child(name),
                    )
                    .child(svg().path(icon).size(px(18.)).text_color(rgb(color)))
                    .child(
                        div()
                            .text_size(px(design::TEXT_SMALL))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(crate::theme::current().text))
                            .child(WeatherState::format_temp(fahrenheit, day.hi_c)),
                    )
                    .child(
                        div()
                            .text_size(px(design::TEXT_LABEL))
                            .text_color(rgb(crate::theme::current().text_dim))
                            .child(WeatherState::format_temp(fahrenheit, day.lo_c)),
                    )
                    .child(
                        div()
                            .text_size(px(design::TEXT_LABEL))
                            .text_color(rgb(crate::theme::current().text_dim))
                            .child(format!("{}%", day.rain)),
                    )
            }))
    }
}

impl kuma_platform::ime::ImeField for WeatherPanelView {
    fn ime_state(&self, cx: &App) -> Option<kuma_platform::ime::ImeState> {
        self.typing(cx).then(|| kuma_platform::ime::ImeState {
            before: self.text.clone(),
            after: String::new(),
            composing: self.composing.clone(),
        })
    }

    fn ime_edit(
        &mut self,
        edit: kuma_platform::ime::ImeEdit,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if crate::typing::ime_edit(
            &mut self.text,
            &mut self.text_selected,
            &mut self.composing,
            edit,
        ) {
            self.search = Search::Idle;
        }
    }
}

impl Render for WeatherPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let config = self.settings.read(cx).weather.clone();
        let fahrenheit = config.fahrenheit;
        let page = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .flex()
            .flex_col()
            .p(px(design::SPACE_XL))
            .gap(px(design::SPACE_LG));
        let content = match config.resolved {
            None => page
                .child(kit::pane_header("Weather"))
                .child(
                    div()
                        .text_size(px(design::TEXT_BODY))
                        .text_color(rgb(crate::theme::current().text))
                        .child("Choose a location to see its weather."),
                )
                .child(self.search_field(window, cx))
                .child(self.under_field(fahrenheit, cx)),
            Some(_) if self.changing => {
                let view = cx.weak_entity();
                let back: kit::OnBack = Rc::new(move |_: &ClickEvent, _, cx| {
                    let _ = view.update(cx, |this, cx| this.set_changing(false, cx));
                });
                page.child(kit::back_header("Location and units", back))
                    .child(self.search_field(window, cx))
                    .child(self.under_field(fahrenheit, cx))
            }
            Some(place) => {
                let page = page.child(self.header(place.label, cx));
                let weather = self.weather.read(cx);
                let stale = weather.stale();
                match &weather.current {
                    Some(current) => page
                        .child(self.current_block(current, fahrenheit, stale))
                        .child(self.forecast_strip(&weather.forecast, fahrenheit, stale)),
                    None if weather.failed => page.child(kit::empty_state(
                        "icons/cloud.svg",
                        "Couldn't get the weather",
                        "It will try again within 15 minutes",
                    )),
                    None => page.child(kit::empty_state(
                        "icons/cloud.svg",
                        "Getting the weather",
                        "This takes a few seconds",
                    )),
                }
            }
        };

        crate::panel::measured_chrome(
            self.geometry,
            content,
            |this| &mut this.geometry.height,
            window,
            cx,
        )
    }
}

fn pin_icon() -> gpui::Svg {
    svg()
        .path("icons/pin.svg")
        .size(px(18.))
        .flex_none()
        .text_color(rgb(crate::theme::current().text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ResolvedLocation;

    /// Draws nothing: a panel needs the shell around it.
    struct Host(Entity<WeatherPanelView>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::Empty
        }
    }

    fn place(label: &str) -> Place {
        Place {
            detail: "Somewhere".into(),
            location: ResolvedLocation {
                label: label.into(),
                lat: "1.0".into(),
                lon: "2.0".into(),
            },
        }
    }

    /// A panel that already has a place, after `keys`.
    fn after(
        keys: &[&str],
        setup: impl Fn(&mut WeatherPanelView, &mut Context<WeatherPanelView>),
        check: impl Fn(&WeatherPanelView),
    ) {
        let mut app = gpui::TestApp::new();
        let mut window = app.open_window(|window, cx| {
            let mut settings = Settings::default();
            settings.weather.query = "Springfield".into();
            settings.weather.resolved = Some(place("Springfield").location);
            let settings = cx.new(|_| settings);
            let weather = cx.new(|_| WeatherState::default());
            let geometry = crate::panel::PanelGeometry {
                width: 300.,
                height: 300.,
                cove: 0.,
            };
            Host(cx.new(|cx| WeatherPanelView::new(weather, settings, window, cx, geometry)))
        });
        window.update(|host, window, cx| {
            host.0.update(cx, |panel, cx| {
                setup(panel, cx);
                for key in keys {
                    let event = KeyDownEvent {
                        keystroke: gpui::Keystroke::parse_with_os(
                            key,
                            gpui::OperatingSystem::Linux,
                        )
                        .unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    };
                    panel.key(&event, window, cx);
                }
                check(panel);
            });
        });
    }

    /// The place field takes an input method only while it shows
    /// (#210), and what it types starts a new search.
    #[test]
    fn the_place_field_takes_an_input_method_while_it_shows() {
        use kuma_platform::ime::{ImeEdit, ImeField};
        after(
            &[],
            |panel, cx| {
                assert!(
                    panel.ime_state(cx).is_none(),
                    "the weather shows, not the field"
                );
                panel.set_changing(true, cx);
                assert!(panel.ime_state(cx).is_some());
                panel.search = Search::Found(vec![place("Springfield")]);
            },
            |_| {},
        );
        let mut app = gpui::TestApp::new();
        let mut window = app.open_window(|window, cx| {
            let settings = cx.new(|_| Settings::default());
            let weather = cx.new(|_| WeatherState::default());
            let geometry = crate::panel::PanelGeometry {
                width: 300.,
                height: 300.,
                cove: 0.,
            };
            Host(cx.new(|cx| WeatherPanelView::new(weather, settings, window, cx, geometry)))
        });
        window.update(|host, window, cx| {
            host.0.update(cx, |panel, cx| {
                // no place yet: the field shows
                assert!(panel.ime_state(cx).is_some());
                panel.search = Search::Found(vec![place("Springfield")]);
                panel.ime_edit(ImeEdit::Compose(Some("とう".into())), window, cx);
                assert_eq!(panel.composing.as_deref(), Some("とう"));
                panel.ime_edit(ImeEdit::Compose(None), window, cx);
                panel.ime_edit(ImeEdit::Commit("東京".into()), window, cx);
                assert_eq!(panel.text, "東京");
                assert!(
                    matches!(panel.search, Search::Idle),
                    "a new search for new text"
                );
            });
        });
    }

    #[test]
    fn enter_takes_a_place_only_when_it_is_the_only_one_found() {
        let found = |count: usize| {
            move |panel: &mut WeatherPanelView, cx: &mut Context<WeatherPanelView>| {
                panel.set_changing(true, cx);
                panel.search = Search::Found(vec![place("Springfield"); count]);
            }
        };
        after(&[], found(1), |panel| {
            assert!(panel.only_match().is_some());
        });
        after(&[], found(2), |panel| {
            assert!(panel.only_match().is_none());
        });
        // and not once the text says something else
        after(&["backspace"], found(1), |panel| {
            assert_eq!(panel.text, "Springfiel");
            assert!(panel.only_match().is_none());
        });
    }

    #[test]
    fn escape_drops_the_selection_then_goes_back_to_the_weather() {
        let change = |panel: &mut WeatherPanelView, cx: &mut Context<WeatherPanelView>| {
            panel.set_changing(true, cx)
        };
        after(&["ctrl-a", "escape"], change, |panel| {
            assert!(panel.changing && !panel.text_selected);
            assert_eq!(panel.text, "Springfield");
        });
        after(&["ctrl-a", "escape", "escape"], change, |panel| {
            assert!(!panel.changing && panel.text.is_empty());
        });
    }

    #[test]
    fn keys_over_the_weather_do_not_type() {
        after(
            &["ctrl-a", "backspace"],
            |panel, _| panel.text = "kept".into(),
            |panel| assert_eq!(panel.text, "kept"),
        );
    }
}

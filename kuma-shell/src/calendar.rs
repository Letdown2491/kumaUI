use crate::keys::KeyTarget as _;
use kuma_platform::design;
use std::time::Duration;

use gpui::{
    App, Context, Div, Entity, FontWeight, Render, SharedString, Window, div, prelude::*, px, rgb,
};
use jiff::ToSpan as _;
use jiff::civil::{Date, date};

use crate::clock::{self, Locale};
use crate::panel_kit as kit;
use crate::settings::Settings;

/// The panel's clock: the one size above the shared text scale.
const TIME_SIZE: f32 = 36.;
/// A month touches at most six weeks. The grid always has six rows, so
/// nothing below or around it moves from month to month.
const GRID_CELLS: usize = 6 * 7;

/// The time and date over a month view. `month_offset` navigates away from the month containing
/// today; today's date is highlighted wherever it actually falls. The panel's
/// height is measured, not fixed: the view refines `geometry.height` from the
/// laid-out content.
pub struct CalendarView {
    settings: Entity<Settings>,
    geometry: crate::panel::PanelGeometry,
    month_offset: i32,
}

impl CalendarView {
    pub fn new(
        settings: Entity<Settings>,
        cx: &mut Context<Self>,
        geometry: crate::panel::PanelGeometry,
    ) -> Self {
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        // redraws when the minute changes, and stops with the panel
        cx.spawn(async move |this, cx| {
            let minute = || clock::now().strftime("%F %H:%M").to_string();
            let mut shown = minute();
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let now = minute();
                let changed = now != shown;
                shown = now;
                let alive = this.update(cx, |_, cx| {
                    if changed {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            settings,
            geometry,
            month_offset: 0,
        }
    }

    fn today() -> Date {
        clock::now().date()
    }

    /// The time, with a smaller AM or PM, over the full date.
    fn now(&self, locale: Locale, cx: &App) -> Div {
        let theme = crate::theme::current();
        let now = clock::now();
        let time = clock::time_label(&now, self.settings.read(cx).clock.twelve_hour);
        let (time, half) = match time.split_once(' ') {
            Some((time, half)) => (time.to_string(), Some(half.to_string())),
            None => (time, None),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(design::SPACE_XS))
            .text_color(rgb(theme.text))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(6.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        div()
                            .text_size(px(TIME_SIZE))
                            .line_height(px(40.))
                            .child(time),
                    )
                    .children(half.map(|half| div().text_size(px(design::TEXT_TITLE)).child(half))),
            )
            .child(div().text_size(px(design::TEXT_HEADING)).child(format!(
                "{}, {}",
                clock::long_date(now.date(), locale),
                now.year()
            )))
    }

    /// How the whole shell shows times. It lives here because the
    /// clock is what people click to change it.
    fn time_format(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::current();
        let current = self.settings.read(cx).clock.twelve_hour;
        kit::setting_row(
            "Time format",
            div()
                .flex()
                .gap(px(design::SPACE_XS))
                .p(px(design::SPACE_XS))
                .rounded(px(design::RADIUS_CONTROL))
                .bg(rgb(theme.inset))
                .children(
                    [(true, "12-hour"), (false, "24-hour")].map(|(twelve, label)| {
                        div()
                            .id(label)
                            .px(px(design::SPACE_MD))
                            .py(px(design::SPACE_XS))
                            .rounded(px(design::RADIUS_CONTROL))
                            .text_size(px(design::TEXT_BODY))
                            .key_stop()
                            .cursor_pointer()
                            .map(|el| {
                                if twelve == current {
                                    el.bg(rgb(theme.accent)).text_color(rgb(theme.accent_text))
                                } else {
                                    el.text_color(rgb(theme.text)).hover(|el| {
                                        el.bg(rgb(crate::theme::current().surface_hover))
                                    })
                                }
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.settings.update(cx, |settings, cx| {
                                    settings.set_twelve_hour(twelve, cx)
                                });
                            }))
                    }),
                ),
        )
    }

    fn step(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.month_offset += delta;
        cx.notify();
    }
}

impl Render for CalendarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let today = Self::today();
        let first = month_first(today, self.month_offset);
        let days = month_days(first);

        let locale = clock::locale();
        let header = format!("{} {}", clock::month_name(first, locale), first.year());

        // content is intrinsic-height (no size_full): the measurement below
        // is the sum of its rows, which becomes the panel height
        let content = div()
            .flex()
            .flex_col()
            .p(px(design::SPACE_LG))
            .gap(px(design::SPACE_MD))
            .child(self.now(locale, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(design::TEXT_HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(crate::theme::current().text))
                            .child(header),
                    )
                    .child(
                        div()
                            .flex()
                            .child(nav_button(
                                "cal-prev",
                                "icons/chevron-left.svg",
                                cx.listener(|this, _, _, cx| this.step(-1, cx)),
                            ))
                            .child(nav_button(
                                "cal-next",
                                "icons/chevron-right.svg",
                                cx.listener(|this, _, _, cx| this.step(1, cx)),
                            )),
                    ),
            )
            .child(weekday_row(locale))
            .child(
                div()
                    .grid()
                    .grid_cols(7)
                    .gap_0p5()
                    .children(days.into_iter().map(|date| match date {
                        None => div().h(px(32.)).into_any_element(),
                        Some(date) => day_cell(date, date == today).into_any_element(),
                    })),
            )
            .child(self.time_format(cx));

        crate::panel::measured_chrome(
            self.geometry,
            content,
            |this| &mut this.geometry.height,
            window,
            cx,
        )
    }
}

/// The first of the month `offset` months from `day`'s. It counts whole
/// months, as shifting the day itself would have to settle the 31st of a
/// short month.
fn month_first(day: Date, offset: i32) -> Date {
    let total = i32::from(day.year()) * 12 + i32::from(day.month()) - 1 + offset;
    date(
        total.div_euclid(12) as i16,
        total.rem_euclid(12) as i8 + 1,
        1,
    )
}

/// The grid's cells for the month opening on `first`, Monday first.
fn month_days(first: Date) -> Vec<Option<Date>> {
    let lead = first.weekday().to_monday_zero_offset() as usize;
    let mut days = vec![None; lead];
    days.extend(
        (1..=first.days_in_month()).map(|day| Some(date(first.year(), first.month(), day))),
    );
    days.resize(GRID_CELLS, None);
    days
}

/// One month-step button: a chevron glyph that hovers, the kit's ghost
/// affordance in a size the header can wear.
fn nav_button(
    id: &str,
    icon: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .size(px(32.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(design::RADIUS_CONTROL))
        .key_stop()
        .cursor_pointer()
        .hover(|el| el.bg(rgb(crate::theme::current().surface)))
        .on_click(on_click)
        .child(
            gpui::svg()
                .path(icon)
                .size(px(14.))
                .text_color(rgb(crate::theme::current().text)),
        )
}

fn weekday_row(locale: Locale) -> Div {
    // Monday-first: 2024-01-01 is a Monday; each initial is the first
    // two characters of the day's abbreviated name in the locale
    // ("Mo", "Di", "Mi" for German), the shape the English const had
    let monday = date(2024, 1, 1);
    div()
        .grid()
        .grid_cols(7)
        .gap_0p5()
        .children((0..7i64).map(|offset| {
            let name: String = clock::weekday_short(monday + offset.days(), locale)
                .chars()
                .take(2)
                .collect();
            div()
                .h(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(design::TEXT_SMALL))
                .text_color(rgb(crate::theme::current().text_dim))
                .child(name)
        }))
}

fn day_cell(date: Date, is_today: bool) -> gpui::Stateful<Div> {
    let day = date.day().to_string();
    let cell = div()
        .id(SharedString::from(format!("day-{}", date)))
        .h(px(32.))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(design::TEXT_BODY))
        .text_color(if is_today {
            rgb(crate::theme::current().accent_text)
        } else {
            rgb(crate::theme::current().text)
        })
        .child(day);
    if is_today {
        // fill the whole cell and round it into the oval badge
        cell.bg(rgb(crate::theme::current().accent))
            .rounded_full()
            .font_weight(FontWeight::SEMIBOLD)
    } else {
        cell.hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_step_across_years() {
        let day = date(2026, 12, 31);
        assert_eq!(month_first(day, 0), date(2026, 12, 1));
        assert_eq!(month_first(day, 1), date(2027, 1, 1));
        assert_eq!(month_first(day, 2), date(2027, 2, 1));
        assert_eq!(month_first(day, -12), date(2025, 12, 1));
        assert_eq!(month_first(date(2027, 1, 15), -1), date(2026, 12, 1));
    }

    #[test]
    fn a_month_starts_under_its_weekday() {
        // December 2026 opens on a Tuesday
        let days = month_days(date(2026, 12, 1));
        assert_eq!(days.len(), GRID_CELLS);
        assert_eq!(days[0], None);
        assert_eq!(days[1], Some(date(2026, 12, 1)));
        assert_eq!(days[31], Some(date(2026, 12, 31)));
        assert_eq!(days[32], None);
        // a Sunday start takes the last column, and fits
        let days = month_days(date(2026, 3, 1));
        assert_eq!(days[6], Some(date(2026, 3, 1)));
        assert_eq!(days[36], Some(date(2026, 3, 31)));
        // a leap day
        assert_eq!(month_days(date(2028, 2, 1)).iter().flatten().count(), 29);
    }
}

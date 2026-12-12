//! A "From ... to ..." row. A press on either time opens its choices
//! in the row itself: a panel takes clicks only inside its own body,
//! so a list hanging out of a short panel could not be clicked.

use gpui::{
    Context, Div, FontWeight, SharedString, Stateful, Window, div, prelude::*, px, rgb, svg,
};
use kuma_platform::design;

use crate::keys::KeyTarget as _;
use crate::settings::format_time;

const CHOICE: f32 = 32.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    From,
    To,
}

/// An hour and a minute.
pub type Time = (u32, u32);

pub struct Schedule {
    pub id: &'static str,
    pub from: Time,
    pub to: Time,
    /// Which time's choices are open.
    pub open: Option<End>,
    /// Whether the quarter hours can be picked too.
    pub minutes: bool,
    pub twelve_hour: bool,
}

/// A whole hour, as short as its clock allows: "10 PM" or "22:00".
pub fn hour_label(hour: u32, twelve_hour: bool) -> String {
    format_time(hour, 0, twelve_hour).replace(":00 ", " ")
}

impl Schedule {
    pub fn render<V: 'static>(
        self,
        cx: &mut Context<V>,
        on_open: impl Fn(&mut V, Option<End>, &mut Context<V>) + Clone + 'static,
        on_pick: impl Fn(&mut V, End, Time, &mut Context<V>) + Clone + 'static,
    ) -> Div {
        let theme = crate::theme::current();
        let word = |text: &'static str| {
            div()
                .text_size(px(design::TEXT_BODY))
                .text_color(rgb(theme.text))
                .child(text)
        };
        let choices = self.open.map(|end| {
            let (hour, minute) = self.time(end);
            let hours = div().flex().flex_col().gap_1().children((0..4).map(|row| {
                div().flex().gap_1().children((0..6).map(|column| {
                    let choice = row * 6 + column;
                    let on_pick = on_pick.clone();
                    self.choice(
                        format!("hour-{choice}"),
                        hour_label(choice, self.twelve_hour),
                        choice == hour,
                        cx.listener(move |this, _, _, cx| on_pick(this, end, (choice, minute), cx)),
                    )
                }))
            }));
            let minutes = self.minutes.then(|| {
                div().flex().gap_1().children([0, 15, 30, 45].map(|choice| {
                    let on_pick = on_pick.clone();
                    self.choice(
                        format!("minute-{choice}"),
                        format!(":{choice:02}"),
                        choice == minute,
                        cx.listener(move |this, _, _, cx| on_pick(this, end, (hour, choice), cx)),
                    )
                }))
            });
            div()
                .flex()
                .flex_col()
                .gap(px(design::SPACE_SM))
                .child(hours)
                .children(minutes)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(design::SPACE_SM))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(design::SPACE_SM))
                    .child(word("From").flex_1())
                    .child(self.button(End::From, on_open.clone(), cx))
                    .child(word("to"))
                    .child(self.button(End::To, on_open, cx)),
            )
            .children(choices)
    }

    fn time(&self, end: End) -> Time {
        match end {
            End::From => self.from,
            End::To => self.to,
        }
    }

    fn button<V: 'static>(
        &self,
        end: End,
        on_open: impl Fn(&mut V, Option<End>, &mut Context<V>) + 'static,
        cx: &mut Context<V>,
    ) -> Stateful<Div> {
        let theme = crate::theme::current();
        let (hour, minute) = self.time(end);
        let open = self.open == Some(end);
        let label = if self.minutes {
            format_time(hour, minute, self.twelve_hour)
        } else {
            hour_label(hour, self.twelve_hour)
        };
        div()
            .id(SharedString::from(format!("{}-{end:?}", self.id)))
            .flex()
            .items_center()
            .gap(px(design::SPACE_SM))
            .h(px(36.))
            .px(px(design::SPACE_MD))
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(theme.inset))
            .border_1()
            .border_color(rgb(if open { theme.accent } else { theme.inset }))
            .cursor_pointer()
            .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
            .text_size(px(design::TEXT_BODY))
            .text_color(rgb(theme.text))
            .child(label)
            .child(
                svg()
                    .path(if open {
                        "icons/arrow-up.svg"
                    } else {
                        "icons/arrow-down.svg"
                    })
                    .size(px(10.))
                    .flex_none()
                    .text_color(rgb(theme.text_dim)),
            )
            .key_stop()
            .on_click(cx.listener(move |this, _, _, cx| {
                on_open(this, (!open).then_some(end), cx);
            }))
    }

    fn choice(
        &self,
        id: String,
        label: String,
        chosen: bool,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> Stateful<Div> {
        let theme = crate::theme::current();
        div()
            .id(SharedString::from(format!("{}-{id}", self.id)))
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .h(px(CHOICE))
            .rounded(px(design::RADIUS_CONTROL))
            .text_size(px(design::TEXT_SMALL))
            .cursor_pointer()
            .map(|el| {
                if chosen {
                    el.bg(rgb(theme.accent))
                        .text_color(rgb(theme.accent_text))
                        .font_weight(FontWeight::SEMIBOLD)
                } else {
                    el.bg(rgb(theme.inset))
                        .text_color(rgb(theme.text))
                        .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
                }
            })
            .key_stop()
            .on_click(on_click)
            .child(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_hours_are_short() {
        assert_eq!(hour_label(0, true), "12 AM");
        assert_eq!(hour_label(22, true), "10 PM");
        assert_eq!(hour_label(7, false), "07:00");
        assert_eq!(hour_label(22, false), "22:00");
    }
}

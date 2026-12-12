//! The options behind Do Not Disturb: quiet hours, and whether urgent
//! notifications still show. The notifications panel and quick
//! settings both hold one.

use gpui::{Context, Entity, Render, Window, div, prelude::*, px};
use kuma_platform::design;

use crate::controls;
use crate::panel_kit as kit;
use crate::schedule::{End, Schedule, hour_label};
use crate::settings::{NotificationSettings, Settings};

/// What quiet hours start as.
const DEFAULT_HOURS: (u8, u8) = (22, 7);

pub struct DndOptions {
    settings: Entity<Settings>,
    open: Option<End>,
    /// The hours from before they were turned off here, to turn back
    /// on with.
    last: Option<(u8, u8)>,
}

/// The quiet hours, when they are on.
pub fn quiet_hours(notifications: &NotificationSettings) -> Option<(u8, u8)> {
    notifications.quiet_from.zip(notifications.quiet_to)
}

/// "10 PM to 7 AM".
pub fn hours_label((from, to): (u8, u8), twelve_hour: bool) -> String {
    let label = |hour: u8| hour_label(hour.into(), twelve_hour);
    format!("{} to {}", label(from), label(to))
}

impl DndOptions {
    pub fn new(settings: Entity<Settings>, cx: &mut Context<Self>) -> Self {
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        Self {
            settings,
            open: None,
            last: None,
        }
    }

    fn toggle_quiet_hours(&mut self, cx: &mut Context<Self>) {
        let on = quiet_hours(&self.settings.read(cx).notifications);
        let next = match on {
            Some(_) => None,
            None => Some(self.last.unwrap_or(DEFAULT_HOURS)),
        };
        self.last = on.or(self.last);
        self.open = None;
        self.settings.update(cx, |settings, cx| {
            settings.set_quiet_hours(next.map(|hours| hours.0), next.map(|hours| hours.1), cx);
        });
    }
}

impl Render for DndOptions {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.settings.read(cx);
        let urgent = settings.notifications.quiet_urgent;
        let hours = quiet_hours(&settings.notifications);
        let twelve_hour = settings.clock.twelve_hour;
        let times = hours.map(|(from, to)| {
            Schedule {
                id: "quiet",
                from: (from.into(), 0),
                to: (to.into(), 0),
                open: self.open,
                minutes: false,
                twelve_hour,
            }
            .render(
                cx,
                |this: &mut Self, open, cx| {
                    this.open = open;
                    cx.notify();
                },
                move |this, end, (hour, _), cx| {
                    this.open = None;
                    let hour = Some(hour as u8);
                    this.settings.update(cx, |settings, cx| match end {
                        End::From => settings.set_quiet_hours(hour, Some(to), cx),
                        End::To => settings.set_quiet_hours(Some(from), hour, cx),
                    });
                },
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(design::SPACE_SM))
            .child(
                kit::card("quiet-hours")
                    .p_0()
                    .gap_0()
                    .child(controls::toggle_row(
                        "toggle-quiet",
                        "icons/moon.svg",
                        "Quiet hours",
                        hours.is_some(),
                        cx.listener(|this, _, _, cx| this.toggle_quiet_hours(cx)),
                    ))
                    .children(times.map(|times| times.px_3p5().pt_1().pb_3())),
            )
            .child(controls::toggle_row_with_note(
                "toggle-quiet-urgent",
                "icons/alert.svg",
                "Allow urgent notifications",
                "Any time do not disturb is on",
                urgent,
                cx.listener(|this, _, _, cx| {
                    this.settings.update(cx, |settings, cx| {
                        let urgent = !settings.notifications.quiet_urgent;
                        settings.set_quiet_urgent(urgent, cx);
                    });
                }),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_hours_need_both_ends() {
        let mut notifications = NotificationSettings::default();
        notifications.quiet_from = Some(22);
        notifications.quiet_to = None;
        assert_eq!(quiet_hours(&notifications), None);
        notifications.quiet_to = Some(7);
        assert_eq!(quiet_hours(&notifications), Some((22, 7)));
        assert_eq!(hours_label((22, 7), true), "10 PM to 7 AM");
        assert_eq!(hours_label((22, 7), false), "22:00 to 07:00");
    }
}

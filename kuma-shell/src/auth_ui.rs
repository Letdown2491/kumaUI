//! What the lock screen and the password prompts share: the password
//! field, and the line under it.

use gpui::{Div, SharedString, div, prelude::*, px, rgb, svg};
use kuma_platform::design::{RADIUS_INNER, SPACE_MD, SPACE_SM, TEXT_BODY, TEXT_HEADING};

use crate::fingerprint;
use crate::lock::AuthNote;

/// The most dots that fit in the lock screen's field.
const MAX_DOTS: usize = 20;
/// The line's height, kept when it is empty so that nothing moves.
const STATUS_HEIGHT: f32 = 20.;

/// The field. The lock screen adds its button at the end.
/// `selected`: all of the password is selected (Ctrl+A), shown over
/// the dots.
pub fn password_field(typed: usize, selected: bool, checking: bool, failed: bool) -> Div {
    let theme = crate::theme::current();
    let text: SharedString = if checking {
        "Checking…".into()
    } else if typed == 0 {
        "Password".into()
    } else {
        "•".repeat(typed.min(MAX_DOTS)).into()
    };
    div()
        .h(px(48.))
        .flex()
        .items_center()
        .gap(px(SPACE_MD))
        .pl(px(14.))
        .pr_1()
        .rounded(px(RADIUS_INNER))
        .border_2()
        .border_color(rgb(if failed {
            crate::theme::URGENT
        } else {
            theme.accent
        }))
        .bg(rgb(theme.inset))
        .child(icon("icons/lock.svg", 18., theme.text_dim))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(TEXT_HEADING))
                .text_color(rgb(if checking || typed == 0 {
                    theme.text_dim
                } else {
                    theme.text
                }))
                .child(crate::typing::text(
                    text,
                    selected && !checking && typed > 0,
                )),
        )
}

/// The line under the field.
#[derive(Debug, PartialEq)]
pub struct Status {
    icon: &'static str,
    text: SharedString,
    pub failed: bool,
}

/// What the line says. `reader_waiting` is whether a touch would do now.
pub fn status(note: Option<&AuthNote>, caps_lock: bool, reader_waiting: bool) -> Option<Status> {
    let line = |icon, text, failed| Some(Status { icon, text, failed });
    match note {
        Some(AuthNote::Failure(text)) => {
            let text = if caps_lock {
                format!("{text} Caps Lock is on.").into()
            } else {
                text.clone()
            };
            line("icons/alert.svg", text, true)
        }
        _ if caps_lock => line("icons/caps-lock.svg", "Caps Lock is on".into(), false),
        Some(AuthNote::Status(text)) => {
            let reader = fingerprint::finger_prompt(text);
            let icon = if reader {
                "icons/fingerprint.svg"
            } else {
                "icons/info.svg"
            };
            line(icon, text.clone(), false)
        }
        None if reader_waiting => line(
            "icons/fingerprint.svg",
            "Touch the fingerprint reader, or type your password".into(),
            false,
        ),
        None => None,
    }
}

pub fn status_line(status: Option<Status>) -> Div {
    let theme = crate::theme::current();
    div()
        .min_h(px(STATUS_HEIGHT))
        .flex()
        .items_center()
        .gap(px(SPACE_SM))
        .text_size(px(TEXT_BODY))
        .when_some(status, |line, status| {
            let color = if status.failed {
                crate::theme::URGENT
            } else {
                theme.text
            };
            line.text_color(rgb(color))
                .child(icon(status.icon, 16., color))
                .child(div().min_w_0().child(status.text))
        })
}

pub fn icon(path: &'static str, size: f32, color: u32) -> gpui::Svg {
    svg()
        .path(path)
        .size(px(size))
        .flex_none()
        .text_color(rgb(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(status: Option<Status>) -> String {
        status
            .map(|status| status.text.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn the_line_says_what_matters_most() {
        let failure = AuthNote::Failure("Wrong password.".into());
        let swipe = AuthNote::Status("Swipe your finger again".into());
        assert_eq!(status(None, false, false), None);
        assert!(text(status(None, false, true)).starts_with("Touch"));
        assert_eq!(text(status(None, true, true)), "Caps Lock is on");
        assert_eq!(
            text(status(Some(&swipe), false, true)),
            "Swipe your finger again"
        );
        // caps lock is a likely reason for a wrong password, so both
        let both = status(Some(&failure), true, true).unwrap();
        assert!(both.failed);
        assert_eq!(both.text.as_ref(), "Wrong password. Caps Lock is on.");
    }
}

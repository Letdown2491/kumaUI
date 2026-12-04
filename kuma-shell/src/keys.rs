//! Using a panel from the keyboard: Tab and the arrows move between its
//! controls, and Enter or Space (gpui's own) clicks the focused one. The
//! outline shows only after a key, and the mouse never moves the focus,
//! so clicking a button leaves a text field its typing.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, BoxShadow, Div, FocusHandle, FocusId, InteractiveElement, KeyDownEvent, Keystroke, MouseButton,
    Pixels, ScrollHandle, Stateful, Window, canvas, point, prelude::*, px, rgb,
};

const OUTLINE: f32 = 2.;

/// A control the keyboard can reach.
pub trait KeyTarget: InteractiveElement {
    /// With the outline. It is drawn inside the control, where nothing
    /// clips it and nothing moves: a light line, and a dark one in it
    /// that shows on a light fill. Contents that fill the control would
    /// cover it, so those use [`KeyTarget::key_target`].
    fn key_stop(self) -> Self {
        self.key_target().focus_visible(|style| {
            let theme = crate::theme::current();
            let line = |color: u32, width: f32| {
                BoxShadow::new(px(0.), px(0.), rgb(color).into())
                    .spread_radius(px(width))
                    .inset()
            };
            // the later one is drawn over the earlier
            style.shadow(vec![line(theme.inset, 2. * OUTLINE), line(theme.text, OUTLINE)])
        })
    }

    fn key_target(self) -> Self {
        self.tab_index(0)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
    }
}

impl<E: InteractiveElement> KeyTarget for E {}

/// The panel's own focus, for when nothing in it has any, or what had
/// it is gone (its page closed). Keys reach only what is focused, so
/// without this not even Escape would work.
pub fn panel_focus(window: &mut Window, cx: &mut App) -> FocusHandle {
    let focus = window.use_keyed_state("panel-focus", cx, |window, cx| {
        cx.on_focus_lost(window, |focus: &mut FocusHandle, window, cx| {
            // the nearest thing around it, so Tab carries on from there
            let around = window.focus_lost_restore_target(cx);
            around.unwrap_or_else(|| focus.clone()).focus(window, cx);
        })
        .detach();
        cx.focus_handle()
    });
    let focus = focus.read(cx).clone();
    if window.focused(cx).is_none() {
        focus.focus(window, cx);
    }
    focus
}

/// Move between the controls. A text field or a slider stops the keys
/// it has a use for first.
pub fn navigate(event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    match direction(&event.keystroke) {
        Some(true) => window.focus_next(cx),
        Some(false) => window.focus_prev(cx),
        None => {}
    }
}

/// Whether a key moves forward. None for one that does not move.
fn direction(key: &Keystroke) -> Option<bool> {
    let modifiers = &key.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform {
        return None;
    }
    match key.key.as_str() {
        "tab" => Some(!modifiers.shift),
        "down" | "right" => Some(true),
        "up" | "left" => Some(false),
        _ => None,
    }
}

/// Which way an arrow moves a slider.
pub fn slide(key: &Keystroke) -> Option<i32> {
    match key.key.as_str() {
        _ if key.modifiers.modified() => None,
        "left" => Some(-1),
        "right" => Some(1),
        _ => None,
    }
}

pub fn is_arrow(key: &Keystroke) -> bool {
    matches!(key.key.as_str(), "up" | "down" | "left" | "right")
}

/// Scrolls a list to the control the keyboard moves to. Only then: the
/// mouse wheel is free to scroll it away again.
#[derive(Clone, Default)]
pub struct Follow {
    scroll: ScrollHandle,
    last: Rc<Cell<Option<FocusId>>>,
}

impl Follow {
    pub fn keep(&self, list: Stateful<Div>) -> Stateful<Div> {
        let Self { scroll, last } = self.clone();
        list.track_scroll(&scroll).child(
            // after the controls, so that they have their places
            canvas(
                move |_, window, _| {
                    let focused = window.focused_bounds();
                    let id = focused.map(|(id, _)| id);
                    let moved = last.replace(id) != id;
                    let Some((_, at)) = focused.filter(|_| moved) else {
                        return;
                    };
                    let view = scroll.bounds();
                    let beside = at.right() <= view.left() || at.left() >= view.right();
                    if beside || !window.last_input_was_keyboard() {
                        return;
                    }
                    let by = reveal((at.top(), at.bottom()), (view.top(), view.bottom()));
                    if by != px(0.) {
                        let offset = scroll.offset();
                        scroll.set_offset(point(offset.x, offset.y + by));
                        window.on_next_frame(|window, _| window.refresh());
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0(),
        )
    }
}

/// How far to move what is at `at` (top, bottom) to show it in `view`.
/// For what is too tall for it, the top.
fn reveal(at: (Pixels, Pixels), view: (Pixels, Pixels)) -> Pixels {
    if at.0 < view.0 || at.1 - at.0 > view.1 - view.0 {
        view.0 - at.0
    } else {
        (view.1 - at.1).min(px(0.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_and_arrows_move_but_shortcuts_do_not() {
        let way = |key: &str| direction(&Keystroke::parse_with_os(key, gpui::OperatingSystem::Linux).unwrap());
        for key in ["tab", "down", "right"] {
            assert_eq!(way(key), Some(true), "{key}");
        }
        for key in ["shift-tab", "up", "left"] {
            assert_eq!(way(key), Some(false), "{key}");
        }
        for key in ["ctrl-tab", "alt-down", "enter", "a"] {
            assert_eq!(way(key), None, "{key}");
        }
        assert_eq!(slide(&Keystroke::parse("left").unwrap()), Some(-1));
        assert_eq!(slide(&Keystroke::parse("shift-left").unwrap()), None);
        assert_eq!(slide(&Keystroke::parse("up").unwrap()), None);
    }

    #[test]
    fn a_list_scrolls_just_far_enough() {
        let by = |top, bottom| reveal((px(top), px(bottom)), (px(100.), px(200.)));
        assert_eq!(by(120., 160.), px(0.));
        assert_eq!(by(190., 230.), px(-30.));
        assert_eq!(by(70., 110.), px(30.));
        // too tall to fit: its top
        assert_eq!(by(150., 300.), px(-50.));
    }
}

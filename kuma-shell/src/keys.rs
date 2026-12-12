//! Using a panel from the keyboard: Tab moves through its controls in
//! order, the arrows move to the nearest one on screen in their
//! direction, and Enter or Space (gpui's own) clicks the focused one. The
//! outline shows only after a key, and the mouse never moves the focus,
//! so clicking a button leaves a text field its typing.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, BoxShadow, Div, FocusHandle, FocusId, InteractiveElement, KeyDownEvent, Keystroke,
    MouseButton, Pixels, ScrollHandle, Stateful, Window, canvas, point, prelude::*, px, rgb,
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
            style.shadow(vec![
                line(theme.inset, 2. * OUTLINE),
                line(theme.text, OUTLINE),
            ])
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
    let Some(step) = step(&event.keystroke) else {
        return;
    };
    let way = match step {
        Step::Tab(forward) => return order(forward, window, cx),
        Step::Arrow(way) => way,
    };
    let stops = window.tab_stop_bounds();
    let Some(at) = stops.iter().find(|(handle, _)| handle.is_focused(window)) else {
        // nothing has the focus yet, or only the panel itself: the
        // arrows start where Tab would
        return order(matches!(way, Way::Down | Way::Right), window, cx);
    };
    let others = stops
        .iter()
        .filter(|(handle, _)| !handle.is_focused(window));
    let beside = nearest(at.1, way, others.clone().map(|(_, bounds)| *bounds));
    // at the edge, the focus stays where it is
    if let Some(handle) = beside
        .and_then(|ix| others.clone().nth(ix))
        .map(|(handle, _)| handle.clone())
    {
        handle.focus(window, cx);
    }
}

fn order(forward: bool, window: &mut Window, cx: &mut App) {
    if forward {
        window.focus_next(cx)
    } else {
        window.focus_prev(cx)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, PartialEq)]
enum Step {
    /// Through the controls in order, forward or back.
    Tab(bool),
    /// To the nearest control in that direction.
    Arrow(Way),
}

/// How a key moves. None for one that does not move.
fn step(key: &Keystroke) -> Option<Step> {
    let modifiers = &key.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform {
        return None;
    }
    let arrow = |way| (!modifiers.shift).then_some(Step::Arrow(way));
    match key.key.as_str() {
        "tab" => Some(Step::Tab(!modifiers.shift)),
        "down" => arrow(Way::Down),
        "up" => arrow(Way::Up),
        "right" => arrow(Way::Right),
        "left" => arrow(Way::Left),
        _ => None,
    }
}

/// Which of `stops` is nearest to `from` in the direction `way`. One that
/// lies wholly past `from`'s edge comes first, and among those, the one
/// with the smallest gap, where a sideways gap counts double, so that
/// Down picks what is under the control over what is closer but off to
/// a side. When nothing lies wholly past the edge, one that overlaps
/// `from` with its middle further along: a switch inside a row that is
/// itself a control.
fn nearest(
    from: Bounds<Pixels>,
    way: Way,
    stops: impl Iterator<Item = Bounds<Pixels>> + Clone,
) -> Option<usize> {
    // (start, end) along the way, and across it; Up and Left flip the
    // sign so that "past" always means larger
    let along = |b: Bounds<Pixels>| -> (f32, f32) {
        let (start, end) = match way {
            Way::Up | Way::Down => (f32::from(b.top()), f32::from(b.bottom())),
            Way::Left | Way::Right => (f32::from(b.left()), f32::from(b.right())),
        };
        match way {
            Way::Down | Way::Right => (start, end),
            Way::Up | Way::Left => (-end, -start),
        }
    };
    let across = |b: Bounds<Pixels>| -> (f32, f32) {
        match way {
            Way::Up | Way::Down => (f32::from(b.left()), f32::from(b.right())),
            Way::Left | Way::Right => (f32::from(b.top()), f32::from(b.bottom())),
        }
    };
    let gap = |a: (f32, f32), b: (f32, f32)| (b.0 - a.1).max(a.0 - b.1).max(0.);
    let middle = |r: (f32, f32)| (r.0 + r.1) / 2.;
    let (from_along, from_across) = (along(from), across(from));
    let best = |wholly: bool| {
        stops
            .clone()
            .enumerate()
            .filter(|(_, b)| {
                let at = along(*b);
                if wholly {
                    // a pixel of overlap still counts: rounded neighbors share an edge
                    at.0 >= from_along.1 - 1.
                } else {
                    let overlaps = gap(from_along, at) == 0. && gap(from_across, across(*b)) == 0.;
                    overlaps && middle(at) > middle(from_along)
                }
            })
            .map(|(ix, b)| {
                let (at, side) = (along(b), across(b));
                let distance = (at.0 - from_along.1).max(0.) + 2. * gap(from_across, side);
                let skew = (middle(side) - middle(from_across)).abs();
                (ix, distance, skew)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)))
            .map(|(ix, _, _)| ix)
    };
    best(true).or_else(|| best(false))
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
        let way =
            |key: &str| step(&Keystroke::parse_with_os(key, gpui::OperatingSystem::Linux).unwrap());
        assert_eq!(way("tab"), Some(Step::Tab(true)));
        assert_eq!(way("shift-tab"), Some(Step::Tab(false)));
        assert_eq!(way("down"), Some(Step::Arrow(Way::Down)));
        assert_eq!(way("up"), Some(Step::Arrow(Way::Up)));
        assert_eq!(way("left"), Some(Step::Arrow(Way::Left)));
        assert_eq!(way("right"), Some(Step::Arrow(Way::Right)));
        for key in ["ctrl-tab", "alt-down", "shift-down", "enter", "a"] {
            assert_eq!(way(key), None, "{key}");
        }
        assert_eq!(slide(&Keystroke::parse("left").unwrap()), Some(-1));
        assert_eq!(slide(&Keystroke::parse("shift-left").unwrap()), None);
        assert_eq!(slide(&Keystroke::parse("up").unwrap()), None);
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), gpui::size(px(w), px(h)))
    }

    #[test]
    fn the_arrows_follow_the_screen_not_the_order() {
        // Settings' shape: a rail of pages on the left, a page of rows on
        // the right, and the rail comes first in the Tab order
        let stops = [
            rect(0., 0., 100., 30.),    // 0 rail: General
            rect(0., 40., 100., 30.),   // 1 rail: Bar
            rect(0., 80., 100., 30.),   // 2 rail: Dock
            rect(120., 0., 300., 30.),  // 3 row one
            rect(120., 45., 300., 30.), // 4 row two
            rect(120., 90., 140., 30.), // 5 row three, left half
            rect(280., 90., 140., 30.), // 6 row three, right half
        ];
        let go = |from: usize, way| {
            nearest(stops[from], way, stops.iter().copied()).filter(|ix| *ix != from)
        };
        // down the rail stays in the rail, though the page comes next in order
        assert_eq!(go(0, Way::Down), Some(1));
        assert_eq!(go(2, Way::Down), None);
        // across to the page: the row beside, not the first one
        assert_eq!(go(1, Way::Right), Some(4));
        assert_eq!(go(4, Way::Left), Some(1));
        // down the page, and within a row split in two
        assert_eq!(go(3, Way::Down), Some(4));
        assert_eq!(go(4, Way::Down), Some(5));
        assert_eq!(go(5, Way::Right), Some(6));
        assert_eq!(go(6, Way::Up), Some(4));
        // at the edge, nothing
        assert_eq!(go(3, Way::Up), None);
        assert_eq!(go(6, Way::Right), None);
    }

    #[test]
    fn a_control_inside_another_still_has_a_neighbor() {
        // a row that is itself a stop, with a switch at its end
        let row = rect(0., 0., 300., 40.);
        let switch = rect(250., 10., 40., 20.);
        let next_row = rect(0., 50., 300., 40.);
        let stops = [row, switch, next_row];
        assert_eq!(nearest(row, Way::Right, [switch].into_iter()), Some(0));
        assert_eq!(nearest(switch, Way::Down, stops.iter().copied()), Some(2));
        // and back out to the row it sits in
        assert_eq!(nearest(switch, Way::Left, [row].into_iter()), Some(0));
        assert_eq!(nearest(switch, Way::Up, [next_row].into_iter()), None);
    }

    /// Three controls, two on top and one under the first, so that the
    /// Tab order (A, B, C) and the screen disagree about what is below A.
    struct Grid {
        /// The panel's own, as `panel_focus` gives it
        panel: FocusHandle,
        a: FocusHandle,
        b: FocusHandle,
        c: FocusHandle,
    }

    impl gpui::Render for Grid {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let stop = |id: &'static str, focus: &FocusHandle| {
                gpui::div()
                    .id(id)
                    .track_focus(focus)
                    .key_stop()
                    .w(px(50.))
                    .h(px(20.))
            };
            gpui::div()
                .size_full()
                .track_focus(&self.panel)
                .on_key_down(navigate)
                .child(
                    gpui::div()
                        .flex()
                        .gap(px(10.))
                        .child(stop("a", &self.a))
                        .child(stop("b", &self.b)),
                )
                .child(gpui::div().flex().mt(px(10.)).child(stop("c", &self.c)))
        }
    }

    #[test]
    fn the_arrow_keys_move_by_what_is_on_screen() {
        let mut app = gpui::TestApp::new();
        let mut window = app.open_window(|_, cx| Grid {
            panel: cx.focus_handle(),
            a: cx.focus_handle().tab_stop(true),
            b: cx.focus_handle().tab_stop(true),
            c: cx.focus_handle().tab_stop(true),
        });
        app.run_until_parked();
        let focused = |window: &mut gpui::TestAppWindow<Grid>| {
            window.update(|grid, window, _| {
                [("a", &grid.a), ("b", &grid.b), ("c", &grid.c)]
                    .into_iter()
                    .find(|(_, focus)| focus.is_focused(window))
                    .map(|(name, _)| name)
            })
        };
        // only the panel focused: Down starts where Tab would
        window.update(|grid, window, cx| grid.panel.focus(window, cx));
        window.simulate_keystroke("down");
        assert_eq!(focused(&mut window), Some("a"));
        // under A is C, though B comes next in the Tab order
        window.simulate_keystroke("down");
        assert_eq!(focused(&mut window), Some("c"));
        window.simulate_keystroke("up");
        assert_eq!(focused(&mut window), Some("a"));
        window.simulate_keystroke("right");
        assert_eq!(focused(&mut window), Some("b"));
        // at the edge the focus stays
        window.simulate_keystroke("right");
        assert_eq!(focused(&mut window), Some("b"));
        // Tab still follows the order
        window.simulate_keystroke("tab");
        assert_eq!(focused(&mut window), Some("c"));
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

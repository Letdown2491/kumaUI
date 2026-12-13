//! Fitting a section of the bar into its third. A crowded one shortens
//! what matters least before anything is cut off: long titles first,
//! then one step of text at a time.

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, LayoutId, Pixels, Style, Window, div, point, prelude::*, px, relative,
    size,
};

use crate::settings::{WidgetKind, WidgetMode};

/// What a title can shrink to before other text gives way.
pub const TITLE_ROOM: f32 = 120.;

const STEPS: u8 = 3;

/// How crowded the section is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Room {
    step: u8,
    /// Only measuring, with titles no wider than [`TITLE_ROOM`].
    pub measuring: bool,
}

impl Room {
    /// How a widget shows itself. One that needs attention keeps its
    /// text, and one set to text has no icon to fall back on.
    pub fn mode(self, kind: WidgetKind, mode: WidgetMode, alert: bool) -> WidgetMode {
        let short = match mode {
            WidgetMode::IconText => WidgetMode::Icon,
            WidgetMode::DateTime => WidgetMode::Time,
            _ => return mode,
        };
        let step = match kind {
            // it goes on saying what is wrong
            WidgetKind::System
            | WidgetKind::Cpu
            | WidgetKind::Ram
            | WidgetKind::Temp
            | WidgetKind::Disk => 1,
            WidgetKind::Bluetooth
            | WidgetKind::Internet
            | WidgetKind::Vpn
            | WidgetKind::PowerProfile
            | WidgetKind::Brightness
            | WidgetKind::Volume
            | WidgetKind::Mic
            | WidgetKind::Status => 2,
            WidgetKind::Battery | WidgetKind::Weather | WidgetKind::Clock => 3,
            // counts of what is waiting, and what is nothing but text
            _ => return mode,
        };
        if self.step >= step && !alert {
            short
        } else {
            mode
        }
    }
}

#[derive(Clone, Copy)]
pub enum Side {
    Left,
    Center,
    Right,
}

/// A section's row, drawn with as little shortened as its width allows.
/// With room for everything, the row is built once.
pub struct Fit {
    side: Side,
    build: Box<dyn Fn(Room, &mut Window, &mut App) -> AnyElement>,
}

pub fn fit(side: Side, build: impl Fn(Room, &mut Window, &mut App) -> AnyElement + 'static) -> Fit {
    Fit {
        side,
        build: Box::new(build),
    }
}

impl Element for Fit {
    type RequestLayoutState = ();
    type PrepaintState = AnyElement;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let Bounds {
            origin,
            size: space,
        } = bounds;
        let natural = size(
            AvailableSpace::MaxContent,
            AvailableSpace::Definite(space.height),
        );
        // widths are rounded to whole pixels
        let fits = |width: Pixels| width <= space.width + px(0.5);

        let mut row = (self.build)(Room::default(), window, cx);
        let width = row.layout_as_root(natural, window, cx).width;
        if fits(width) {
            let spare = (space.width - width).max(px(0.));
            let x = match self.side {
                Side::Left => px(0.),
                Side::Center => spare / 2.,
                Side::Right => spare,
            };
            row.prepaint_at(origin + point(x, px(0.)), window, cx);
            return row;
        }

        let step = (0..STEPS)
            .find(|&step| {
                let mut row = (self.build)(
                    Room {
                        step,
                        measuring: true,
                    },
                    window,
                    cx,
                );
                fits(row.layout_as_root(natural, window, cx).width)
            })
            .unwrap_or(STEPS);
        let row = (self.build)(
            Room {
                step,
                measuring: false,
            },
            window,
            cx,
        );
        let mut row = div()
            .w(space.width)
            .h(space.height)
            .flex()
            .map(|el| match self.side {
                Side::Left => el,
                Side::Center => el.justify_center(),
                Side::Right => el.justify_end(),
            })
            .child(row)
            .into_any_element();
        row.layout_as_root(space.map(AvailableSpace::Definite), window, cx);
        row.prepaint_at(origin, window, cx);
        row
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        row: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        row.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_important_text_goes_first_and_warnings_stay() {
        use WidgetMode::*;
        let at = |step| Room {
            step,
            measuring: false,
        };
        let cases = [
            (WidgetKind::System, IconText, 1, Icon),
            (WidgetKind::Volume, IconText, 2, Icon),
            (WidgetKind::Battery, IconText, 3, Icon),
            (WidgetKind::Clock, DateTime, 3, Time),
        ];
        for (kind, full, step, short) in cases {
            assert_eq!(at(step - 1).mode(kind, full, false), full, "{kind:?}");
            assert_eq!(at(step).mode(kind, full, false), short, "{kind:?}");
            assert_eq!(at(STEPS).mode(kind, full, true), full, "{kind:?}");
        }
        // a count of what is waiting, and text with no icon
        assert_eq!(
            at(STEPS).mode(WidgetKind::Notifications, IconText, false),
            IconText
        );
        assert_eq!(at(STEPS).mode(WidgetKind::Cpu, Text, false), Text);
        assert_eq!(at(STEPS).mode(WidgetKind::Clock, Date, false), Date);
    }
}

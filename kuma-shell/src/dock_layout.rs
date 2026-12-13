//! Where everything in the dock goes: its sizes, its items along the
//! edge, and where a dragged app would land. Numbers only, so the tests
//! cover every case without a screen.
//!
//! "Along" runs beside the screen edge, and "across" runs away from it.
//! Item positions count from the start of the card, before scrolling.

use crate::settings::{DockPosition, DockSize};

pub const GAP: f32 = 8.;
pub const PADDING: f32 = 8.;
/// The line between pinned and running apps.
pub const DIVIDER: f32 = 1.;
/// A detached dock's distance from the screen edge.
const FLOAT: f32 = 8.;
/// Room kept free at each end of the edge.
const MARGIN: f32 = 16.;
/// How far past the dock a drag goes before it is off it, so an unsteady
/// hand does not unpin anything.
const SLACK: f32 = 16.;

/// What a dock's surface is made for. It is fixed when the surface
/// opens, so a change opens it again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub position: DockPosition,
    pub size: DockSize,
    /// Over the windows, rather than taking space from them.
    pub auto_hide: bool,
    /// Against the screen edge, rather than floating off it.
    pub attached: bool,
}

impl Shape {
    /// The space between the dock and the screen edge.
    pub fn float(self) -> f32 {
        if self.attached { 0. } else { FLOAT }
    }

    /// Clear space past the dock, for the label of an app dragged off
    /// it. Clicks go through it. Beside a side dock, it is the label's
    /// width.
    pub fn room(self) -> f32 {
        if self.position.is_horizontal() {
            48.
        } else {
            180.
        }
    }

    /// The surface's size across. Icons that shrink leave more of it
    /// clear: resizing a surface under the pointer moves what is on it.
    pub fn surface(self) -> f32 {
        strip(self.size) + self.float() + self.room()
    }
}

/// A dock's thickness at a size.
pub fn strip(size: DockSize) -> f32 {
    size.cell() + 2. * PADDING
}

/// Where a dragged app would land.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spot {
    /// The gap among the pins, counted as they stand: 0 is before the
    /// first, and the pin count is after the last.
    Place(usize),
    /// Off the dock, which unpins it.
    Off,
    /// Somewhere that changes nothing.
    Nowhere,
}

/// The dock at its current size, with its current items: the launcher
/// button, the pins, then running apps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub size: DockSize,
    /// The items before the pins: 1 with the launcher button.
    first_pin: usize,
    pins: usize,
    count: usize,
    /// Where the card starts along the edge, and its length.
    pub offset: f32,
    pub length: f32,
}

impl Layout {
    /// The largest size that fits, up to the one chosen. Past the
    /// smallest, the dock scrolls.
    pub fn new(chosen: DockSize, launcher: bool, pins: usize, running: usize, edge: f32) -> Layout {
        let first_pin = usize::from(launcher);
        let mut layout = Layout {
            size: chosen,
            first_pin,
            pins,
            count: first_pin + pins + running,
            offset: 0.,
            length: 0.,
        };
        let room = (edge - 2. * MARGIN).max(0.);
        while layout.content() > room
            && let Some(smaller) = layout.size.smaller()
        {
            layout.size = smaller;
        }
        layout.length = layout.content().min(room);
        layout.offset = ((edge - layout.length) / 2.).max(0.);
        layout
    }

    fn step(&self) -> f32 {
        self.size.cell() + GAP
    }

    /// Where an item starts.
    pub fn start(&self, index: usize) -> f32 {
        let divided = self.divided() && index >= self.first_pin + self.pins;
        PADDING + index as f32 * self.step() + if divided { DIVIDER + GAP } else { 0. }
    }

    fn divided(&self) -> bool {
        self.pins > 0 && self.count > self.first_pin + self.pins
    }

    /// Where the divider starts, if there is one.
    pub fn divider(&self) -> Option<f32> {
        self.divided()
            .then(|| self.start(self.first_pin + self.pins) - GAP - DIVIDER)
    }

    /// The length of everything, shown or not.
    fn content(&self) -> f32 {
        match self.count {
            0 => 0.,
            count => self.start(count - 1) + self.size.cell() + PADDING,
        }
    }

    /// How far the dock can scroll: 0 when everything fits.
    pub fn overflow(&self) -> f32 {
        (self.content() - self.length).max(0.)
    }

    /// The middle of a gap among the pins.
    pub fn gap_middle(&self, place: usize) -> f32 {
        PADDING + (self.first_pin + place) as f32 * self.step() - GAP / 2.
    }

    /// Where an app dragged here would land. `along` is on the surface,
    /// and `across` counts from the screen edge.
    pub fn spot(&self, shape: Shape, along: f32, across: f32, scrolled: f32, pinned: bool) -> Spot {
        let off = across > shape.float() + strip(self.size) + SLACK
            || along < self.offset - SLACK
            || along > self.offset + self.length + SLACK;
        if off {
            return if pinned { Spot::Off } else { Spot::Nowhere };
        }
        let first = PADDING + self.first_pin as f32 * self.step();
        let at = along - self.offset + scrolled - first;
        if at < -GAP || at > self.pins as f32 * self.step() {
            return Spot::Nowhere;
        }
        // past the middle of a pin, it goes after it
        let place = ((at - self.size.cell() / 2.) / self.step()).floor() + 1.;
        Spot::Place((place.max(0.) as usize).min(self.pins))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDGE: f32 = 1280.;

    fn shape(attached: bool) -> Shape {
        Shape {
            position: DockPosition::Bottom,
            size: DockSize::Medium,
            auto_hide: false,
            attached,
        }
    }

    #[test]
    fn items_sit_in_order_with_a_divider_after_the_pins() {
        let layout = Layout::new(DockSize::Medium, true, 2, 1, EDGE);
        let starts: Vec<f32> = (0..4).map(|index| layout.start(index)).collect();
        assert_eq!(starts, [8., 64., 120., 185.]);
        assert_eq!(layout.divider(), Some(176.));
        assert_eq!(layout.length, 241.);
        assert_eq!(layout.offset, (EDGE - 241.) / 2.);
        assert_eq!(layout.overflow(), 0.);
        // nothing to divide: no pins, or nothing else running
        assert_eq!(
            Layout::new(DockSize::Medium, true, 0, 2, EDGE).divider(),
            None
        );
        assert_eq!(
            Layout::new(DockSize::Medium, true, 2, 0, EDGE).divider(),
            None
        );
        // and nothing at all
        assert_eq!(Layout::new(DockSize::Medium, false, 0, 0, EDGE).length, 0.);
    }

    #[test]
    fn a_crowded_dock_shrinks_before_it_scrolls() {
        // 20 items: 1368 long at large, 1128 at medium, 968 at small
        let fit = |edge| {
            let layout = Layout::new(DockSize::Large, true, 19, 0, edge);
            (layout.size, layout.overflow())
        };
        assert_eq!(fit(1400.), (DockSize::Large, 0.));
        assert_eq!(fit(1399.), (DockSize::Medium, 0.));
        assert_eq!(fit(1160.), (DockSize::Medium, 0.));
        assert_eq!(fit(1159.), (DockSize::Small, 0.));
        assert_eq!(fit(1000.), (DockSize::Small, 0.));
        assert_eq!(fit(900.), (DockSize::Small, 100.));
        // it never grows past the size chosen
        assert_eq!(
            Layout::new(DockSize::Small, true, 1, 0, EDGE).size,
            DockSize::Small
        );
    }

    #[test]
    fn every_place_among_the_pins_can_be_reached() {
        let layout = Layout::new(DockSize::Medium, true, 3, 2, EDGE);
        let spot = |at: f32| layout.spot(shape(true), layout.offset + at, 30., 0., true);
        // the pins are at 64, 120 and 176, and the divider at 232
        assert_eq!(spot(60.), Spot::Place(0));
        assert_eq!(spot(87.), Spot::Place(0));
        assert_eq!(spot(89.), Spot::Place(1));
        assert_eq!(spot(143.), Spot::Place(1));
        assert_eq!(spot(145.), Spot::Place(2));
        assert_eq!(spot(201.), Spot::Place(3));
        assert_eq!(spot(230.), Spot::Place(3));
        // the launcher button and the running apps are not among them
        assert_eq!(spot(30.), Spot::Nowhere);
        assert_eq!(spot(260.), Spot::Nowhere);
        // the line sits in the middle of the gap
        assert_eq!(layout.gap_middle(0), 60.);
        assert_eq!(layout.gap_middle(3), 228.);
    }

    #[test]
    fn off_the_dock_unpins_only_a_pin() {
        let layout = Layout::new(DockSize::Medium, true, 3, 2, EDGE);
        let spot = |shape, along: f32, across, pinned| {
            layout.spot(shape, layout.offset + along, across, 0., pinned)
        };
        // a little way off is still on it
        assert_eq!(spot(shape(true), 100., 80., true), Spot::Place(1));
        assert_eq!(spot(shape(true), 100., 81., true), Spot::Off);
        assert_eq!(spot(shape(true), 100., 81., false), Spot::Nowhere);
        // a detached dock is further out
        assert_eq!(spot(shape(false), 100., 88., true), Spot::Place(1));
        assert_eq!(spot(shape(false), 100., 89., true), Spot::Off);
        // past either end
        assert_eq!(spot(shape(true), -17., 30., true), Spot::Off);
        assert_eq!(spot(shape(true), layout.length + 17., 30., true), Spot::Off);
    }

    #[test]
    fn a_scrolled_dock_places_by_what_is_shown() {
        let layout = Layout::new(DockSize::Small, true, 30, 0, 600.);
        let spot = |scrolled| layout.spot(shape(true), layout.offset + 100., 30., scrolled, true);
        assert_eq!(spot(0.), Spot::Place(1));
        assert_eq!(spot(96.), Spot::Place(3));
    }
}

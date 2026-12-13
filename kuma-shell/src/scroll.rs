//! Scrolling over a bar widget or a dock app, turned into whole steps. A wheel
//! notch, a fraction of one from a high-resolution wheel, and each of
//! the many small moves in a touchpad swipe all arrive as the same
//! event, so acting once per event made one swipe dozens of steps.

use std::time::{Duration, Instant};

use gpui::ScrollDelta;

use crate::settings::WidgetKind;

/// What gpui reports for one wheel notch (its `SCROLL_LINES`).
const NOTCH_LINES: f32 = 3.;
/// Touchpad travel for one step, about 30px of scrolling: gpui
/// triples what the compositor sends.
const SWIPE_STEP: f32 = 90.;
/// gpui reports no end to a swipe, so a pause this long is the end.
const GESTURE_GAP: Duration = Duration::from_millis(300);
/// Fractions of a notch rarely sum to exactly one.
const ROUNDING: f32 = 0.001;

/// What a swipe does as it goes on. A wheel steps once per notch
/// either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Swipe {
    /// Another step for every [`SWIPE_STEP`]: a level to set.
    Repeats,
    /// One step until the fingers pause: an act, like skipping a track.
    Once,
}

/// The gesture so far. One is enough for a bar or a dock: the pointer
/// is over one thing (a `K`) at a time, and moving to another starts
/// over.
pub struct ScrollSteps<K = WidgetKind> {
    source: Option<(K, bool)>,
    last: Option<Instant>,
    /// Steps not yet taken, as a signed fraction of one.
    travel: f32,
    stepped: bool,
}

impl<K> Default for ScrollSteps<K> {
    fn default() -> Self {
        Self {
            source: None,
            last: None,
            travel: 0.,
            stepped: false,
        }
    }
}

impl<K: PartialEq> ScrollSteps<K> {
    /// The steps this event completes: positive is up, zero is most
    /// of a swipe. Sideways movement never steps.
    pub fn take(&mut self, over: K, delta: ScrollDelta, swipe: Swipe, now: Instant) -> i32 {
        let (x, y, touchpad) = match delta {
            ScrollDelta::Pixels(delta) => (
                f32::from(delta.x) / SWIPE_STEP,
                f32::from(delta.y) / SWIPE_STEP,
                true,
            ),
            ScrollDelta::Lines(delta) => (delta.x / NOTCH_LINES, delta.y / NOTCH_LINES, false),
        };
        let paused = self
            .last
            .is_none_or(|last| now.duration_since(last) >= GESTURE_GAP);
        let source = Some((over, touchpad));
        if paused || self.source != source {
            self.travel = 0.;
            self.stepped = false;
        }
        self.source = source;
        // sideways movement still keeps a swipe going
        self.last = Some(now);
        if y.abs() <= x.abs() {
            return 0;
        }
        // turning back starts from here, not from what was left over
        if self.travel * y < 0. {
            self.travel = 0.;
        }
        self.travel += y;
        let steps = (self.travel + ROUNDING.copysign(self.travel)).trunc();
        self.travel -= steps;
        let steps = steps as i32;
        if !touchpad || swipe == Swipe::Repeats || steps == 0 {
            return steps;
        }
        if std::mem::replace(&mut self.stepped, true) {
            0
        } else {
            steps.signum()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px};

    const VOLUME: WidgetKind = WidgetKind::Volume;
    const MEDIA: WidgetKind = WidgetKind::Media;

    /// Feeds events a few milliseconds apart.
    struct Hand {
        steps: ScrollSteps,
        now: Instant,
    }

    impl Hand {
        fn new() -> Self {
            Hand {
                steps: ScrollSteps::default(),
                now: Instant::now(),
            }
        }

        fn pause(&mut self) {
            self.now += GESTURE_GAP;
        }

        fn wheel(&mut self, widget: WidgetKind, notches: f32) -> i32 {
            self.now += Duration::from_millis(10);
            let delta = ScrollDelta::Lines(point(0., notches * NOTCH_LINES));
            self.steps.take(widget, delta, Swipe::Once, self.now)
        }

        fn swipe(
            &mut self,
            widget: WidgetKind,
            swipe: Swipe,
            events: usize,
            x: f32,
            y: f32,
        ) -> i32 {
            (0..events)
                .map(|_| {
                    self.now += Duration::from_millis(10);
                    let delta = ScrollDelta::Pixels(point(px(x), px(y)));
                    self.steps.take(widget, delta, swipe, self.now)
                })
                .sum()
        }
    }

    #[test]
    fn a_wheel_steps_once_per_notch() {
        let mut hand = Hand::new();
        assert_eq!(hand.wheel(MEDIA, 1.), 1);
        assert_eq!(hand.wheel(MEDIA, 1.), 1);
        assert_eq!(hand.wheel(MEDIA, -1.), -1);
        // two notches in one event
        assert_eq!(hand.wheel(MEDIA, 2.), 2);
    }

    #[test]
    fn a_high_resolution_wheel_adds_up_to_its_notches() {
        for parts in [3, 8, 15, 120] {
            let mut hand = Hand::new();
            let part = 1. / parts as f32;
            let mut notch = |sign: f32| -> Vec<i32> {
                (0..parts)
                    .map(|_| hand.wheel(VOLUME, sign * part))
                    .collect()
            };
            for sign in [1., 1., -1.] {
                let steps = notch(sign);
                assert_eq!(steps.iter().sum::<i32>(), sign as i32, "{parts} parts");
                assert_eq!(steps[parts - 1], sign as i32, "{parts} parts");
            }
        }
    }

    #[test]
    fn a_swipe_sets_a_level_by_distance() {
        let mut hand = Hand::new();
        let step = SWIPE_STEP / 10.;
        assert_eq!(hand.swipe(VOLUME, Swipe::Repeats, 9, 0., step), 0);
        assert_eq!(hand.swipe(VOLUME, Swipe::Repeats, 2, 0., step), 1);
        assert_eq!(hand.swipe(VOLUME, Swipe::Repeats, 20, 0., step), 2);
        // turning back does not owe the leftover
        assert_eq!(hand.swipe(VOLUME, Swipe::Repeats, 11, 0., -step), -1);
        // a brush, then a later one, never add up
        hand.pause();
        assert_eq!(hand.swipe(VOLUME, Swipe::Repeats, 6, 0., step), 0);
        hand.pause();
        assert_eq!(hand.swipe(VOLUME, Swipe::Repeats, 6, 0., step), 0);
    }

    #[test]
    fn a_swipe_acts_once_until_a_pause() {
        let mut hand = Hand::new();
        assert_eq!(hand.swipe(MEDIA, Swipe::Once, 60, 0., 12.), 1);
        // even turning back within it
        assert_eq!(hand.swipe(MEDIA, Swipe::Once, 60, 0., -12.), 0);
        hand.pause();
        assert_eq!(hand.swipe(MEDIA, Swipe::Once, 60, 0., -12.), -1);
        // one fast event worth several steps is still one act
        hand.pause();
        assert_eq!(hand.swipe(MEDIA, Swipe::Once, 1, 0., SWIPE_STEP * 4.), 1);
    }

    #[test]
    fn sideways_never_steps() {
        let mut hand = Hand::new();
        assert_eq!(hand.swipe(MEDIA, Swipe::Once, 60, 12., 0.), 0);
        assert_eq!(hand.swipe(VOLUME, Swipe::Repeats, 60, -12., 4.), 0);
        let delta = ScrollDelta::Lines(point(NOTCH_LINES, 0.));
        assert_eq!(hand.steps.take(VOLUME, delta, Swipe::Repeats, hand.now), 0);
    }

    #[test]
    fn another_widget_starts_over() {
        let mut hand = Hand::new();
        assert_eq!(hand.swipe(VOLUME, Swipe::Repeats, 9, 0., 9.), 0);
        assert_eq!(hand.swipe(MEDIA, Swipe::Once, 9, 0., 9.), 0);
        assert_eq!(hand.swipe(MEDIA, Swipe::Once, 2, 0., 9.), 1);
    }
}

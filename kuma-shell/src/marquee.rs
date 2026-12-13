//! The media widget's label: cut off with an ellipsis at rest, and a
//! title too long for it scrolls through once when the track changes
//! or the pointer arrives. It stops by itself: a label that kept
//! moving would repaint the bar for as long as the music played.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    HighlightStyle, SharedString, StyledText, TextAlign, canvas, div, point, prelude::*, px, rgb,
};

const MAX_WIDTH: f32 = 240.;
const HEIGHT: f32 = 18.;
const TEXT_SIZE: f32 = kuma_platform::design::TEXT_BODY;
/// Pixels per second: slow enough to read.
const SPEED: f32 = 40.;
/// Still at the start, so the eye can find the first word, and at the
/// end, so it can finish the last.
const HOLD: Duration = Duration::from_millis(1200);
/// Each step repaints the whole bar, and at this speed 30 a second
/// still moves little more than a pixel at a time.
const FRAME: Duration = Duration::from_millis(33);
/// The most a pass can take. A bar that is not painting cannot say
/// the pass is over.
pub const MAX_PASS: Duration = Duration::from_secs(30);

/// How long until the label next needs a paint, None once its pass is
/// over. The paint sets it and the bar's one timer follows it: were
/// each paint to schedule the next, every other reason to repaint the
/// bar would add another chain of them.
#[derive(Clone)]
pub struct Pace(Rc<Cell<Option<Duration>>>);

impl Default for Pace {
    fn default() -> Self {
        Pace(Rc::new(Cell::new(Some(FRAME))))
    }
}

impl Pace {
    pub fn get(&self) -> Option<Duration> {
        self.0.get()
    }
}

/// The title, and the artist in a quieter color after it.
pub struct Label {
    pub title: String,
    pub artist: String,
    pub title_color: u32,
    pub artist_color: u32,
}

impl Label {
    /// The whole text, and where the title's color ends.
    fn text(&self) -> (SharedString, usize) {
        match (self.title.is_empty(), self.artist.is_empty()) {
            (false, true) => (self.title.clone().into(), self.title.len()),
            (true, _) => (self.artist.clone().into(), self.artist.len()),
            (false, false) => (
                format!("{} · {}", self.title, self.artist).into(),
                self.title.len(),
            ),
        }
    }
}

/// How far the text has moved left, and how long that holds. None
/// once the pass is over.
fn step(elapsed: Duration, overflow: f32) -> Option<(f32, Duration)> {
    if overflow <= 0. {
        return None;
    }
    let arrives = HOLD + Duration::from_secs_f32(overflow / SPEED);
    let ends = arrives + HOLD;
    if elapsed < HOLD {
        Some((0., HOLD - elapsed))
    } else if elapsed < arrives {
        let moved = (elapsed - HOLD).as_secs_f32() * SPEED;
        Some((moved.min(overflow), FRAME))
    } else if elapsed < ends {
        Some((overflow, ends - elapsed))
    } else {
        None
    }
}

/// The label, and the pass it is on: when that began, and its pace.
/// None is at rest.
pub fn label(label: Label, pass: Option<(Instant, Pace)>) -> gpui::Stateful<gpui::Div> {
    let (text, split) = label.text();
    let (title_color, artist_color) = (label.title_color, label.artist_color);
    let resting = StyledText::new(text.clone()).with_highlights([(
        split..text.len(),
        HighlightStyle {
            color: Some(rgb(artist_color).into()),
            ..HighlightStyle::default()
        },
    )]);
    div()
        .id("media-label")
        .relative()
        .min_w_0()
        .max_w(px(MAX_WIDTH))
        .h(px(HEIGHT))
        .flex()
        .items_center()
        .overflow_hidden()
        .text_size(px(TEXT_SIZE))
        .text_color(rgb(title_color))
        .child(
            // during a pass this only holds the width
            div()
                .min_w_0()
                .truncate()
                .when(pass.is_some(), |el| el.opacity(0.))
                .child(resting),
        )
        .when_some(pass, |el, (started, pace)| {
            el.child(
                canvas(
                    move |bounds, window, cx| {
                        let style = window.text_style();
                        let mut title = style.to_run(split);
                        title.color = rgb(title_color).into();
                        let mut artist = style.to_run(text.len() - split);
                        artist.color = rgb(artist_color).into();
                        let runs: Vec<_> = [title, artist]
                            .into_iter()
                            .filter(|run| run.len > 0)
                            .collect();
                        let line =
                            window
                                .text_system()
                                .shape_line(text, px(TEXT_SIZE), &runs, None);
                        let overflow = f32::from(line.width() - bounds.size.width);
                        let next = (!cx.reduce_motion())
                            .then(|| step(started.elapsed(), overflow))
                            .flatten();
                        pace.0.set(next.map(|(_, wait)| wait));
                        (line, next.map_or(0., |(moved, _)| moved))
                    },
                    move |bounds, (line, moved), window, cx| {
                        let origin = point(bounds.left() - px(moved), bounds.top());
                        let _ = line.paint(
                            origin,
                            bounds.size.height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_holds_moves_holds_and_ends() {
        let ms = Duration::from_millis;
        let at = |millis| step(ms(millis), 80.);
        // one paint covers each hold
        assert_eq!(at(0), Some((0., HOLD)));
        assert_eq!(at(1000), Some((0., ms(200))));
        assert_eq!(at(1200), Some((0., FRAME)));
        assert_eq!(at(2200), Some((40., FRAME)));
        // the whole overflow and no further
        assert_eq!(at(3200), Some((80., HOLD)));
        assert_eq!(at(4300), Some((80., ms(100))));
        assert_eq!(at(4400), None);
    }

    #[test]
    fn a_label_that_fits_never_moves() {
        assert_eq!(step(Duration::ZERO, 0.), None);
        assert_eq!(step(Duration::ZERO, -30.), None);
    }

    #[test]
    fn the_text_splits_where_the_title_ends() {
        let text = |title: &str, artist: &str| {
            let (text, split) = Label {
                title: title.into(),
                artist: artist.into(),
                title_color: 0,
                artist_color: 0,
            }
            .text();
            (text.to_string(), split)
        };
        assert_eq!(text("Été", "Band"), ("Été · Band".into(), "Été".len()));
        assert_eq!(text("Song", ""), ("Song".into(), 4));
        assert_eq!(text("", "Band"), ("Band".into(), 4));
    }
}

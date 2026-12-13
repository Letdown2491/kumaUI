//! When the System widget speaks up. A reading has to stay at its
//! limit for a while before it warns, and drop clearly below it before
//! the warning goes, so a busy moment says nothing and a reading that
//! hovers at the limit does not flicker.

use std::time::{Duration, Instant};

/// How long a reading stays at its limit before it warns.
const HOLD: Duration = Duration::from_secs(10);
/// How far below its limit a reading drops before its warning goes.
const CLEAR: u32 = 5;
/// Readings further apart than this are not one stretch: nothing was
/// watching in between.
const GAP: Duration = Duration::from_secs(8);
/// CPU, memory and disk, in percent.
pub const PERCENT_LIMIT: u32 = 90;
/// The CPU temperature when its sensor names no limit worth using.
pub const TEMP_LIMIT: u32 = 90;

/// In the order they matter: with several over, the bar has room for
/// one, and the first is the one to act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    Temperature,
    Memory,
    Disk,
    Cpu,
}

impl Metric {
    pub const ALL: [Metric; 4] = [
        Metric::Temperature,
        Metric::Memory,
        Metric::Disk,
        Metric::Cpu,
    ];
}

/// One metric over its limit, and its latest reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alert {
    pub metric: Metric,
    pub value: u32,
}

impl Alert {
    pub fn text(&self) -> String {
        match self.metric {
            Metric::Temperature => format!("CPU {}°C", self.value),
            Metric::Memory => format!("Memory {}%", self.value),
            Metric::Disk => format!("Disk {}%", self.value),
            Metric::Cpu => format!("CPU {}%", self.value),
        }
    }
}

/// What the widget writes beside its icon, and whether each part
/// warns. Without numbers it says only the most important warning.
/// With them, CPU and memory are always there, and the others join
/// while they warn. The system pass repaints the bar when this
/// changes, so it must hold everything the widget shows.
pub fn bar_text(
    alerts: &[Alert],
    cpu: Option<u32>,
    memory: Option<u32>,
    numbers: bool,
) -> Vec<(String, bool)> {
    if !numbers {
        return alerts
            .iter()
            .take(1)
            .map(|alert| (alert.text(), true))
            .collect();
    }
    let warns = |metric| alerts.iter().any(|alert| alert.metric == metric);
    let mut parts: Vec<_> = alerts
        .iter()
        .filter(|alert| matches!(alert.metric, Metric::Temperature | Metric::Disk))
        .map(|alert| (alert.text(), true))
        .collect();
    for (metric, value) in [(Metric::Cpu, cpu), (Metric::Memory, memory)] {
        if let Some(value) = value {
            parts.push((Alert { metric, value }.text(), warns(metric)));
        }
    }
    parts
}

#[derive(Clone, Copy, Debug, Default)]
struct Track {
    over_since: Option<Instant>,
    warning: bool,
}

impl Track {
    fn feed(&mut self, value: u32, limit: u32, now: Instant) {
        if value >= limit {
            let since = *self.over_since.get_or_insert(now);
            self.warning |= now.duration_since(since) >= HOLD;
        } else {
            self.over_since = None;
            self.warning &= value + CLEAR > limit;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Alerts {
    tracks: [Track; 4],
    last: Option<Instant>,
}

impl Alerts {
    /// Takes one round of readings, each with its limit and in
    /// [`Metric::ALL`]'s order, and returns what warns, most important
    /// first. A missing reading drops its warning: nothing can say it
    /// still holds.
    pub fn feed(&mut self, readings: [Option<(u32, u32)>; 4], now: Instant) -> Vec<Alert> {
        if self.last.is_some_and(|last| now.duration_since(last) > GAP) {
            self.tracks = Default::default();
        }
        self.last = Some(now);
        let mut alerts = Vec::new();
        for ((track, metric), reading) in self.tracks.iter_mut().zip(Metric::ALL).zip(readings) {
            let Some((value, limit)) = reading else {
                *track = Track::default();
                continue;
            };
            track.feed(value, limit, now);
            if track.warning {
                alerts.push(Alert { metric, value });
            }
        }
        alerts
    }
}

/// The temperature to warn at, from the limits the sensor names (its
/// `max` and `crit`, in degrees). Sensors report placeholders like
/// 65261, and a chip slows itself down at its limit, so this takes the
/// lowest believable one and warns a little before it.
pub fn temp_limit(named: &[Option<u32>]) -> u32 {
    named
        .iter()
        .flatten()
        .copied()
        .filter(|limit| (70..=110).contains(limit))
        .min()
        .map_or(TEMP_LIMIT, |limit| (limit - CLEAR).min(95))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds memory alone, every 2 seconds, and returns whether each
    /// reading left it warning.
    fn memory(values: &[u32]) -> Vec<bool> {
        let start = Instant::now();
        let mut alerts = Alerts::default();
        values
            .iter()
            .enumerate()
            .map(|(i, &value)| {
                let now = start + Duration::from_secs(2 * i as u64);
                !alerts
                    .feed([None, Some((value, 90)), None, None], now)
                    .is_empty()
            })
            .collect()
    }

    #[test]
    fn a_warning_waits_out_a_busy_moment() {
        // four seconds over says nothing, and a dip starts the wait again
        assert_eq!(memory(&[95, 95, 95, 50]), [false; 4]);
        assert_eq!(memory(&[95, 95, 95, 95, 89, 95, 95, 95, 95]), [false; 9]);
        // ten seconds at the limit itself warns
        assert_eq!(
            memory(&[90, 90, 90, 90, 90, 90]),
            [false, false, false, false, false, true]
        );
    }

    #[test]
    fn a_warning_does_not_flicker_at_the_limit() {
        let mut values = vec![92; 6];
        values.extend([89, 91, 88, 86, 85]);
        let shown = memory(&values);
        assert_eq!(shown[5..], [true, true, true, true, true, false]);
    }

    #[test]
    fn several_warnings_come_in_order() {
        let start = Instant::now();
        let mut alerts = Alerts::default();
        let readings = [
            Some((96, 90)),
            Some((93, 90)),
            Some((40, 90)),
            Some((99, 90)),
        ];
        assert!(alerts.feed(readings, start).is_empty());
        alerts.feed(readings, start + Duration::from_secs(5));
        let shown = alerts.feed(readings, start + HOLD);
        let text: Vec<_> = shown.iter().map(Alert::text).collect();
        assert_eq!(text, ["CPU 96°C", "Memory 93%", "CPU 99%"]);
    }

    #[test]
    fn a_missing_reading_or_a_gap_starts_over() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let over = [None, Some((95, 90)), None, None];
        let warning = || {
            let mut alerts = Alerts::default();
            for secs in [0, 5, 10] {
                alerts.feed(over, at(secs));
            }
            alerts
        };
        assert_eq!(warning().feed(over, at(12)).len(), 1);
        // the sensor stopped answering
        let mut alerts = warning();
        assert!(alerts.feed([None; 4], at(12)).is_empty());
        assert!(alerts.feed(over, at(14)).is_empty());
        // nothing was read for a minute
        assert!(warning().feed(over, at(70)).is_empty());
    }

    #[test]
    fn numbers_stay_when_something_warns() {
        let alert = |metric, value| Alert { metric, value };
        let text = |alerts: &[Alert], numbers| bar_text(alerts, Some(12), Some(93), numbers);
        // quiet: nothing, or the one that matters most
        assert!(text(&[], false).is_empty());
        let both = [alert(Metric::Memory, 93), alert(Metric::Disk, 95)];
        assert_eq!(text(&both, false), [("Memory 93%".into(), true)]);
        // numbers: CPU and memory stay, and the disk joins them
        assert_eq!(
            text(&[], true),
            [("CPU 12%".into(), false), ("Memory 93%".into(), false)]
        );
        assert_eq!(
            text(&both, true),
            [
                ("Disk 95%".into(), true),
                ("CPU 12%".into(), false),
                ("Memory 93%".into(), true)
            ]
        );
    }

    #[test]
    fn the_temperature_limit_is_a_believable_one() {
        assert_eq!(temp_limit(&[None, None]), TEMP_LIMIT);
        // placeholders, and firmware limits far too high to warn at
        assert_eq!(temp_limit(&[Some(65261), Some(0)]), TEMP_LIMIT);
        assert_eq!(temp_limit(&[Some(118), None]), TEMP_LIMIT);
        assert_eq!(temp_limit(&[Some(85), Some(95)]), 80);
        assert_eq!(temp_limit(&[Some(100), Some(100)]), 95);
        assert_eq!(temp_limit(&[None, Some(110)]), 95);
    }
}

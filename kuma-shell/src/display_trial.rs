//! Display changes that must be confirmed (#179). A change that could
//! leave a screen unusable is applied but not saved until the user keeps
//! it. Otherwise, the setting goes back to how it was. This module does
//! not depend on Settings, so closing Settings changes nothing.

use std::time::Duration;

use anyhow::{Context as _, Result, bail};

use crate::displays::{self, Applied, ModeSpec, Output, Pin, Saved, Transform};

/// How often to read the displays while niri makes a change, and how
/// many times. It answers before it starts, so its answer is no proof.
const READ_EVERY: Duration = Duration::from_millis(150);
const READS: usize = 14;

/// What the logic needs from niri and the store, so tests can stand in.
pub(crate) trait Displays {
    fn probe(&self) -> Result<Vec<Output>>;
    fn apply(&self, output: &str, pin: &Pin) -> Result<Applied>;
    fn saved(&self, output: &str) -> Result<Saved>;
    fn persist(&self, output: &str, pin: &Pin) -> Result<()>;
    fn wait(&self, time: Duration);
}

pub(crate) struct Niri;

impl Displays for Niri {
    fn probe(&self) -> Result<Vec<Output>> {
        displays::probe()
    }
    fn apply(&self, output: &str, pin: &Pin) -> Result<Applied> {
        displays::apply(output, pin)
    }
    fn saved(&self, output: &str) -> Result<Saved> {
        displays::saved(output)
    }
    fn persist(&self, output: &str, pin: &Pin) -> Result<()> {
        displays::persist(output, pin)
    }
    fn wait(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// The one setting a change is about, as niri reports it.
#[derive(Clone, Debug, PartialEq)]
enum Seen {
    On(bool),
    Mode(Option<ModeSpec>),
    Scale(f64),
    Transform(Transform),
    Vrr(bool),
}

/// None if the display is missing, or is off and so has no such setting.
fn seen(outputs: &[Output], name: &str, pin: &Pin) -> Option<Seen> {
    let output = outputs.iter().find(|output| output.name == name)?;
    if let Pin::Off(_) = pin {
        return Some(Seen::On(output.enabled));
    }
    if !output.enabled {
        return None;
    }
    match pin {
        Pin::Mode(_) => Some(Seen::Mode(output.mode_spec())),
        Pin::Scale(_) => Some(Seen::Scale(output.scale)),
        Pin::Transform(_) => Some(Seen::Transform(output.transform)),
        Pin::Vrr(_) => Some(Seen::Vrr(output.vrr_enabled)),
        Pin::Off(_) | Pin::Position(_) => None,
    }
}

/// A change in use but not saved.
#[derive(Clone, Debug)]
pub(crate) struct Trial {
    pub output: String,
    pin: Pin,
    /// every display before the change
    before: Vec<Output>,
    /// the changed setting, once niri had settled
    after: Option<Seen>,
    /// what to try when going back, in order
    back: Vec<Pin>,
}

#[derive(Debug)]
pub(crate) enum Started {
    /// Waiting to be kept.
    Trial(Trial),
    /// Already what is shown, so there was nothing to confirm.
    Saved,
    /// The display is not connected, so there is nothing to look at and
    /// the change was saved.
    SavedForLater,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Saved,
    /// Kept and still in use, but saving it failed, and why.
    NotSaved(String),
    WentBack,
    /// Something else had already replaced the change, so it was left.
    Replaced,
    /// The display is not connected, or its lid is closed. niri was told
    /// to go back, and does when the display returns.
    Disconnected,
}

/// Apply a change, and remember how to go back from it.
pub(crate) fn start(niri: &impl Displays, output: &str, pin: Pin) -> Result<Started> {
    let before = niri.probe().context("could not read the displays")?;
    if matches!(pin, Pin::Off(true)) && displays::would_leave_no_display(&before, output) {
        bail!("{output} is the only display that is on");
    }
    let was = seen(&before, output, &pin);
    let back = ways_back(&before, output, &pin, niri.saved(output).ok());
    if was.is_some() && back.is_empty() {
        bail!("there would be no way to go back");
    }
    let applied = niri.apply(output, &pin);
    let shown = match &pin {
        Pin::Mode(mode @ Some(_)) => was == Some(Seen::Mode(*mode)),
        Pin::Scale(Some(scale)) => was == Some(Seen::Scale(*scale)),
        _ => false,
    };
    match &applied {
        Ok(Applied::Yes) if shown => {
            niri.persist(output, &pin)?;
            return Ok(Started::Saved);
        }
        Ok(answer) if *answer == Applied::OutputMissing || was.is_none() => {
            niri.persist(output, &pin)?;
            return Ok(Started::SavedForLater);
        }
        _ => {}
    }
    let after =
        settle(niri, |now| seen(now, output, &pin) != was).and_then(|now| seen(&now, output, &pin));
    // niri may have made the change without its answer arriving
    if after == was {
        applied?;
    }
    Ok(Started::Trial(Trial {
        output: output.to_string(),
        pin,
        before,
        after,
        back,
    }))
}

/// Save the change, if it is still the one in use. If not, go back.
pub(crate) fn keep(niri: &impl Displays, trial: &Trial) -> Result<Ended> {
    let now = niri.probe().ok();
    let now = now.and_then(|now| seen(&now, &trial.output, &trial.pin));
    if now.is_none() || now != trial.after {
        return go_back(niri, trial);
    }
    Ok(match niri.persist(&trial.output, &trial.pin) {
        Ok(()) => Ended::Saved,
        Err(err) => Ended::NotSaved(format!("{err:#}")),
    })
}

/// Put the setting back, and check that the displays are as they were.
pub(crate) fn go_back(niri: &impl Displays, trial: &Trial) -> Result<Ended> {
    let was = seen(&trial.before, &trial.output, &trial.pin);
    if let Ok(now) = niri.probe() {
        let now = seen(&now, &trial.output, &trial.pin);
        // only a change that was seen to happen can be seen to be gone
        if now.is_some() && trial.after.is_some() && trial.after != was && now != trial.after {
            return Ok(Ended::Replaced);
        }
    }
    let mut failed = None;
    for pin in &trial.back {
        match niri.apply(&trial.output, pin) {
            Ok(Applied::OutputMissing) => return Ok(Ended::Disconnected),
            Ok(Applied::Yes) => {}
            Err(err) => {
                failed = Some(err);
                continue;
            }
        }
        let now = settle(niri, |now| restored(&trial.before, now, trial, pin));
        let Some(now) = now else { continue };
        if restored(&trial.before, &now, trial, pin) {
            return Ok(Ended::WentBack);
        }
        if seen(&now, &trial.output, &trial.pin).is_none() {
            return Ok(Ended::Disconnected);
        }
    }
    match failed {
        Some(err) => Err(err),
        None => bail!("the displays are not as they were"),
    }
}

/// Read the displays until `done` and two reads in a row agree, or time
/// runs out. The last read, if there was one.
pub(crate) fn settle(
    niri: &impl Displays,
    done: impl Fn(&[Output]) -> bool,
) -> Option<Vec<Output>> {
    let mut last: Option<Vec<Output>> = None;
    for _ in 0..READS {
        niri.wait(READ_EVERY);
        let Ok(now) = niri.probe() else { continue };
        let same = last.as_ref() == Some(&now);
        let finished = same && done(&now);
        last = Some(now);
        if finished {
            break;
        }
    }
    last
}

/// Whether the changed display, and every other one that is still on, is
/// as it was. Displays can turn VRR on and off by themselves. When one
/// comes or goes, such as a laptop's on closing its lid, the rest move.
fn restored(before: &[Output], now: &[Output], trial: &Trial, back: &Pin) -> bool {
    fn on(outputs: &[Output]) -> Vec<&str> {
        outputs
            .iter()
            .filter(|o| o.enabled)
            .map(|o| o.name.as_str())
            .collect()
    }
    let same_set = on(before) == on(now);
    now.iter().any(|is| is.name == trial.output)
        && before.iter().all(|was| {
            let Some(is) = now.iter().find(|is| is.name == was.name) else {
                return true;
            };
            let changed = was.name == trial.output;
            if !changed && !(was.enabled && is.enabled) {
                return true;
            }
            let vrr = !changed
                || !matches!(back, Pin::Vrr(None | Some(false)))
                || is.vrr_enabled == was.vrr_enabled;
            is.enabled == was.enabled
                && is.mode_spec() == was.mode_spec()
                && is.scale == was.scale
                && is.transform == was.transform
                && (!same_set || (is.x, is.y) == (was.x, was.y))
                && vrr
        })
}

/// What could undo a change, best first. A saved choice (or niri's
/// default) goes before what niri reports, which says neither that a
/// scale is automatic nor that VRR is on demand, and may add the panel's
/// own rotation. The mode that was in use is known to work, so it is
/// the only one tried.
fn ways_back(before: &[Output], name: &str, pin: &Pin, saved: Option<Saved>) -> Vec<Pin> {
    let Some(was) = before.iter().find(|output| output.name == name) else {
        return Vec::new();
    };
    let (saved, reported) = match pin {
        Pin::Off(_) => (None, Some(Pin::Off(!was.enabled))),
        Pin::Mode(_) => (None, was.mode_spec().map(|mode| Pin::Mode(Some(mode)))),
        Pin::Scale(_) => (
            saved.map(|saved| Pin::Scale(saved.scale)),
            Some(Pin::Scale(Some(was.scale))),
        ),
        Pin::Transform(_) => (
            saved.map(|saved| Pin::Transform(saved.transform)),
            Some(Pin::Transform(was.transform)),
        ),
        Pin::Vrr(_) => (
            saved.map(|saved| Pin::Vrr(saved.vrr)),
            Some(Pin::Vrr(was.vrr_enabled.then_some(false))),
        ),
        Pin::Position(_) => (None, None),
    };
    let mut ways: Vec<Pin> = saved.into_iter().chain(reported).collect();
    ways.dedup();
    ways
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const ENDS: [fn(&Fake, &Trial) -> Result<Ended>; 2] = [keep, go_back];

    /// niri as these tests need it: it answers first and changes later,
    /// and works out an automatic scale from the mode.
    struct Fake {
        outputs: RefCell<Vec<Output>>,
        auto_scale: Cell<bool>,
        pending: RefCell<Vec<(String, Pin)>>,
        saved: Saved,
        stored: RefCell<Vec<(String, Pin)>>,
        sent: RefCell<Vec<Pin>>,
        refuse: Cell<bool>,
        ignore: Cell<bool>,
        cannot_save: Cell<bool>,
        lose_answer: Cell<bool>,
    }

    fn mode(width: u16) -> displays::Mode {
        displays::Mode {
            width,
            height: 1000,
            refresh_mhz: 60_000,
            preferred: false,
        }
    }

    fn spec(width: u16) -> ModeSpec {
        ModeSpec {
            width,
            height: 1000,
            refresh_mhz: Some(60_000),
        }
    }

    fn output(name: &str, x: i32) -> Output {
        Output {
            name: name.into(),
            make: String::new(),
            model: String::new(),
            enabled: true,
            modes: vec![mode(4000), mode(2000)],
            current_mode: Some(0),
            vrr_supported: true,
            vrr_enabled: false,
            scale: 2.,
            transform: Transform::Normal,
            x,
            y: 0,
            logical_width: 2000,
            logical_height: 500,
        }
    }

    impl Fake {
        fn new() -> Self {
            Self {
                outputs: RefCell::new(vec![output("A", 0), output("B", 2000)]),
                auto_scale: Cell::new(true),
                pending: RefCell::default(),
                saved: Saved::default(),
                stored: RefCell::default(),
                sent: RefCell::default(),
                refuse: Cell::new(false),
                ignore: Cell::new(false),
                cannot_save: Cell::new(false),
                lose_answer: Cell::new(false),
            }
        }

        fn edit(&self, name: &str, edit: impl Fn(&mut Output)) {
            edit(
                self.outputs
                    .borrow_mut()
                    .iter_mut()
                    .find(|o| o.name == name)
                    .unwrap(),
            );
        }

        fn change(&self, name: &str, pin: &Pin) {
            self.edit(name, |o| match pin {
                Pin::Off(off) => o.enabled = !off,
                Pin::Mode(Some(spec)) => {
                    o.current_mode = o.modes.iter().position(|mode| mode.width == spec.width);
                }
                Pin::Scale(scale) => {
                    self.auto_scale.set(scale.is_none());
                    o.scale = scale.unwrap_or(2.);
                }
                Pin::Transform(transform) => o.transform = *transform,
                Pin::Vrr(vrr) => o.vrr_enabled = *vrr == Some(false),
                Pin::Mode(None) | Pin::Position(_) => {}
            });
            if self.auto_scale.get() {
                self.edit(name, |o| {
                    o.scale = if o.current_mode == Some(0) { 2. } else { 1. };
                });
            }
        }

        fn trial(&self, pin: Pin) -> Trial {
            match start(self, "A", pin).unwrap() {
                Started::Trial(trial) => trial,
                other => panic!("expected a trial, got {other:?}"),
            }
        }

        fn a(&self) -> Output {
            self.outputs.borrow()[0].clone()
        }
    }

    impl Displays for Fake {
        fn probe(&self) -> Result<Vec<Output>> {
            Ok(self.outputs.borrow().clone())
        }
        fn apply(&self, output: &str, pin: &Pin) -> Result<Applied> {
            if self.refuse.get() {
                bail!("refused");
            }
            self.sent.borrow_mut().push(pin.clone());
            if !self.outputs.borrow().iter().any(|o| o.name == output) {
                return Ok(Applied::OutputMissing);
            }
            if !self.ignore.get() {
                self.pending.borrow_mut().push((output.into(), pin.clone()));
            }
            if self.lose_answer.get() {
                bail!("timed out");
            }
            Ok(Applied::Yes)
        }
        fn saved(&self, _: &str) -> Result<Saved> {
            Ok(self.saved.clone())
        }
        fn persist(&self, output: &str, pin: &Pin) -> Result<()> {
            if self.cannot_save.get() {
                bail!("disk full");
            }
            self.stored.borrow_mut().push((output.into(), pin.clone()));
            Ok(())
        }
        fn wait(&self, _: Duration) {
            let pending = std::mem::take(&mut *self.pending.borrow_mut());
            for (name, pin) in pending {
                self.change(&name, &pin);
            }
        }
    }

    #[test]
    fn nothing_is_saved_until_it_is_kept() {
        let niri = Fake::new();
        let pin = Pin::Mode(Some(spec(2000)));
        let trial = niri.trial(pin.clone());
        assert_eq!(niri.a().current_mode, Some(1));
        assert!(niri.stored.borrow().is_empty());
        assert_eq!(keep(&niri, &trial).unwrap(), Ended::Saved);
        assert_eq!(*niri.stored.borrow(), [("A".to_string(), pin)]);
    }

    #[test]
    fn going_back_restores_the_mode_and_the_scale_it_moved() {
        let niri = Fake::new();
        let trial = niri.trial(Pin::Mode(Some(spec(2000))));
        assert_eq!(niri.a().scale, 1., "the automatic scale followed the mode");
        assert_eq!(go_back(&niri, &trial).unwrap(), Ended::WentBack);
        assert_eq!((niri.a().current_mode, niri.a().scale), (Some(0), 2.));
        assert!(niri.auto_scale.get() && niri.stored.borrow().is_empty());
    }

    #[test]
    fn an_automatic_scale_goes_back_to_automatic() {
        let niri = Fake::new();
        let trial = niri.trial(Pin::Scale(Some(3.)));
        assert_eq!(go_back(&niri, &trial).unwrap(), Ended::WentBack);
        assert!(niri.auto_scale.get());
        assert_eq!(niri.sent.borrow().last(), Some(&Pin::Scale(None)));
    }

    #[test]
    fn a_scale_that_was_never_saved_goes_back_to_what_was_shown() {
        let niri = Fake::new();
        niri.change("A", &Pin::Scale(Some(1.5)));
        let trial = niri.trial(Pin::Scale(Some(3.)));
        assert_eq!(go_back(&niri, &trial).unwrap(), Ended::WentBack);
        assert_eq!(niri.a().scale, 1.5);
        assert_eq!(
            niri.sent.borrow()[1..],
            [Pin::Scale(None), Pin::Scale(Some(1.5))]
        );
    }

    #[test]
    fn vrr_goes_back_to_on_demand_if_that_was_saved() {
        let mut niri = Fake::new();
        niri.saved.vrr = Some(true);
        let trial = niri.trial(Pin::Vrr(Some(false)));
        assert_eq!(go_back(&niri, &trial).unwrap(), Ended::WentBack);
        assert_eq!(niri.sent.borrow().last(), Some(&Pin::Vrr(Some(true))));
    }

    #[test]
    fn rotation_and_a_display_turned_off_go_back() {
        for pin in [Pin::Transform(Transform::Rotate90), Pin::Off(true)] {
            let niri = Fake::new();
            let trial = niri.trial(pin);
            assert_eq!(go_back(&niri, &trial).unwrap(), Ended::WentBack);
            assert_eq!(
                (niri.a().enabled, niri.a().transform),
                (true, Transform::Normal)
            );
        }
    }

    #[test]
    fn the_last_display_cannot_be_turned_off() {
        let niri = Fake::new();
        niri.edit("B", |o| o.enabled = false);
        assert!(start(&niri, "A", Pin::Off(true)).is_err());
        assert!(niri.sent.borrow().is_empty());
    }

    #[test]
    fn a_reload_that_replaced_the_change_is_left_alone_and_not_saved() {
        for end in ENDS {
            let niri = Fake::new();
            let trial = niri.trial(Pin::Scale(Some(3.)));
            niri.edit("A", |o| o.scale = 1.25);
            assert_eq!(end(&niri, &trial).unwrap(), Ended::Replaced);
            assert_eq!(niri.a().scale, 1.25);
            assert!(niri.stored.borrow().is_empty());
        }
    }

    #[test]
    fn a_change_that_comes_late_is_still_undone() {
        let niri = Fake::new();
        niri.ignore.set(true);
        let pin = Pin::Mode(Some(spec(2000)));
        let trial = niri.trial(pin.clone());
        niri.ignore.set(false);
        niri.change("A", &pin);
        assert_eq!(keep(&niri, &trial).unwrap(), Ended::WentBack);
        assert_eq!(niri.a().current_mode, Some(0));
        assert!(niri.stored.borrow().is_empty());
    }

    #[test]
    fn an_unplugged_display_still_goes_back_and_is_never_saved() {
        for end in ENDS {
            let niri = Fake::new();
            let trial = niri.trial(Pin::Mode(Some(spec(2000))));
            niri.outputs.borrow_mut().remove(0);
            assert_eq!(end(&niri, &trial).unwrap(), Ended::Disconnected);
            assert_eq!(
                niri.sent.borrow().last(),
                Some(&Pin::Mode(Some(spec(4000))))
            );
            assert!(niri.stored.borrow().is_empty());
        }
    }

    #[test]
    fn unplugging_another_display_does_not_look_like_a_failure() {
        let niri = Fake::new();
        let trial = niri.trial(Pin::Scale(Some(3.)));
        niri.outputs.borrow_mut().pop();
        niri.edit("A", |o| o.x = 500);
        assert_eq!(go_back(&niri, &trial).unwrap(), Ended::WentBack);
    }

    #[test]
    fn a_disconnected_display_is_saved_right_away() {
        let niri = Fake::new();
        let pin = Pin::Scale(Some(3.));
        assert!(matches!(
            start(&niri, "C", pin).unwrap(),
            Started::SavedForLater
        ));
        assert_eq!(niri.stored.borrow().len(), 1);
    }

    #[test]
    fn choosing_what_is_already_shown_does_not_ask() {
        for pin in [Pin::Mode(Some(spec(4000))), Pin::Scale(Some(2.))] {
            let niri = Fake::new();
            assert!(matches!(start(&niri, "A", pin).unwrap(), Started::Saved));
            assert_eq!(niri.stored.borrow().len(), 1);
        }
    }

    #[test]
    fn a_change_whose_answer_was_lost_still_asks() {
        let niri = Fake::new();
        niri.lose_answer.set(true);
        let trial = niri.trial(Pin::Scale(Some(3.)));
        niri.lose_answer.set(false);
        assert_eq!(go_back(&niri, &trial).unwrap(), Ended::WentBack);
    }

    #[test]
    fn closing_the_lid_does_not_look_like_a_failure() {
        for (closed, ended) in [("A", Ended::Disconnected), ("B", Ended::WentBack)] {
            let niri = Fake::new();
            let trial = niri.trial(Pin::Transform(Transform::Rotate90));
            niri.edit(closed, |o| o.enabled = false);
            assert_eq!(go_back(&niri, &trial).unwrap(), ended);
            assert_eq!(niri.a().transform, Transform::Normal);
        }
    }

    #[test]
    fn failures_are_reported() {
        let niri = Fake::new();
        niri.refuse.set(true);
        assert!(start(&niri, "A", Pin::Scale(Some(3.))).is_err());
        niri.refuse.set(false);

        let trial = niri.trial(Pin::Scale(Some(3.)));
        niri.cannot_save.set(true);
        assert_eq!(
            keep(&niri, &trial).unwrap(),
            Ended::NotSaved("disk full".into())
        );

        niri.refuse.set(true);
        assert!(go_back(&niri, &trial).is_err(), "niri refused");
        niri.refuse.set(false);
        niri.ignore.set(true);
        assert!(
            go_back(&niri, &trial).is_err(),
            "niri said yes and did nothing"
        );
    }
}

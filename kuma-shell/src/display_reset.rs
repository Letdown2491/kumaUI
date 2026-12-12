//! A display's Reset, confirmed like a single change (#181). The saved
//! settings stay in `local.kdl` while niri tries its defaults through
//! temporary changes, and leave the file only when the user keeps them.
//! Going back sets the saved values again. If the shell stops partway,
//! the file never changed, so the next login has the old settings.

use anyhow::{Result, bail};

use crate::display_trial::{Displays, Ended, Niri, settle};
use crate::displays::{self, Applied, Output, Pin};

/// What a Reset needs from the store, beside what a single change needs.
pub(crate) trait Store: Displays {
    fn saved_pins(&self, output: &str) -> Result<Vec<Pin>>;
    fn forget(&self, output: &str, expected: &[Pin]) -> Result<bool>;
}

impl Store for Niri {
    fn saved_pins(&self, output: &str) -> Result<Vec<Pin>> {
        displays::saved_pins(output)
    }
    fn forget(&self, output: &str, expected: &[Pin]) -> Result<bool> {
        displays::forget(output, expected)
    }
}

/// A Reset in use but not saved.
#[derive(Clone, Debug)]
pub(crate) struct ResetTrial {
    pub output: String,
    /// what was saved, which is what going back sets again
    saved: Vec<Pin>,
    /// every display before the Reset
    before: Vec<Output>,
}

#[derive(Debug)]
pub(crate) enum Started {
    /// Waiting to be kept.
    Trial(ResetTrial),
    /// Nothing that could hide a screen changed, so it was saved.
    Saved,
    /// Nothing was saved for this display.
    Nothing,
}

/// Try niri's defaults for everything saved for `output`. It asks only
/// when a display that is on would change its mode, scale, rotation, or
/// VRR. Otherwise the saved settings go at once.
pub(crate) fn start(niri: &impl Store, output: &str) -> Result<Started> {
    let saved = niri.saved_pins(output)?;
    if saved.is_empty() {
        return Ok(Started::Nothing);
    }
    let before = niri.probe()?;
    let shown = before.iter().any(|o| o.name == output && o.enabled);
    let asks = saved
        .iter()
        .any(|pin| pin.asks() && !matches!(pin, Pin::Off(_)));
    if !shown || !asks {
        if !niri.forget(output, &saved)? {
            bail!("the saved settings for {output} changed while resetting");
        }
        return Ok(Started::Saved);
    }
    let trial = ResetTrial {
        output: output.to_string(),
        saved,
        before,
    };
    for pin in &trial.saved {
        if let Err(err) = niri.apply(output, &pin.default_of()) {
            // undo what did apply; the error says what went wrong
            let _ = go_back(niri, &trial);
            return Err(err);
        }
    }
    settle(niri, |_| true);
    Ok(Started::Trial(trial))
}

/// Forget the saved settings, unless they were edited meanwhile: then
/// niri has already reloaded the edit, and it is left alone.
pub(crate) fn keep(niri: &impl Store, trial: &ResetTrial) -> Result<Ended> {
    Ok(match niri.forget(&trial.output, &trial.saved) {
        Ok(true) => Ended::Saved,
        Ok(false) => Ended::Replaced,
        Err(err) => Ended::NotSaved(format!("{err:#}")),
    })
}

/// Set the saved values again, and check that the displays are as they
/// were. Settings edited meanwhile are left alone.
pub(crate) fn go_back(niri: &impl Store, trial: &ResetTrial) -> Result<Ended> {
    if niri.saved_pins(&trial.output)? != trial.saved {
        return Ok(Ended::Replaced);
    }
    let mut failed = None;
    for pin in &trial.saved {
        match niri.apply(&trial.output, pin) {
            Ok(Applied::OutputMissing) => return Ok(Ended::Disconnected),
            Ok(Applied::Yes) => {}
            Err(err) => failed = Some(err),
        }
    }
    let now = settle(niri, |now| as_before(&trial.before, now, &trial.output));
    match now {
        Some(now) if as_before(&trial.before, &now, &trial.output) => Ok(Ended::WentBack),
        Some(now) if !now.iter().any(|o| o.name == trial.output && o.enabled) => {
            Ok(Ended::Disconnected)
        }
        _ => match failed {
            Some(err) => Err(err),
            None => bail!("the displays are not as they were"),
        },
    }
}

/// Whether the reset display is as it was. Its position counts only
/// while the same displays are on, since one coming or going moves the
/// rest. VRR is left out: displays turn it on and off by themselves.
fn as_before(before: &[Output], now: &[Output], name: &str) -> bool {
    fn on(outputs: &[Output]) -> Vec<&str> {
        outputs
            .iter()
            .filter(|o| o.enabled)
            .map(|o| o.name.as_str())
            .collect()
    }
    let (Some(was), Some(is)) = (
        before.iter().find(|o| o.name == name),
        now.iter().find(|o| o.name == name),
    ) else {
        return false;
    };
    is.enabled == was.enabled
        && is.mode_spec() == was.mode_spec()
        && is.scale == was.scale
        && is.transform == was.transform
        && (on(before) != on(now) || (is.x, is.y) == (was.x, was.y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::displays::{Mode, ModeSpec, Saved, Transform};
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    fn spec(width: u16) -> ModeSpec {
        ModeSpec {
            width,
            height: 1000,
            refresh_mhz: Some(60_000),
        }
    }

    fn output(name: &str, x: i32) -> Output {
        let mode = |width| Mode {
            width,
            height: 1000,
            refresh_mhz: 60_000,
            preferred: width == 4000,
        };
        Output {
            name: name.into(),
            make: String::new(),
            model: String::new(),
            enabled: true,
            modes: vec![mode(4000), mode(2000)],
            current_mode: Some(1),
            vrr_supported: true,
            vrr_enabled: false,
            scale: 1.5,
            transform: Transform::Normal,
            x,
            y: 0,
            logical_width: 2000,
            logical_height: 500,
        }
    }

    /// niri and the store as these tests need them. Display A runs its
    /// saved settings: the 2000-wide mode at scale 1.5. Its defaults are
    /// the 4000-wide mode at scale 2.
    struct Fake {
        outputs: RefCell<Vec<Output>>,
        store: RefCell<Vec<Pin>>,
        refuse: Cell<bool>,
        cannot_save: Cell<bool>,
    }

    impl Fake {
        fn new(saved: Vec<Pin>) -> Self {
            Self {
                outputs: RefCell::new(vec![output("A", 0), output("B", 2000)]),
                store: RefCell::new(saved),
                refuse: Cell::new(false),
                cannot_save: Cell::new(false),
            }
        }

        fn a(&self) -> Output {
            self.outputs.borrow()[0].clone()
        }

        fn trial(&self) -> ResetTrial {
            match start(self, "A").unwrap() {
                Started::Trial(trial) => trial,
                other => panic!("expected a trial, got {other:?}"),
            }
        }
    }

    impl Displays for Fake {
        fn probe(&self) -> Result<Vec<Output>> {
            Ok(self.outputs.borrow().clone())
        }
        fn apply(&self, name: &str, pin: &Pin) -> Result<Applied> {
            if self.refuse.get() {
                bail!("refused");
            }
            let mut outputs = self.outputs.borrow_mut();
            let Some(o) = outputs.iter_mut().find(|o| o.name == name) else {
                return Ok(Applied::OutputMissing);
            };
            match pin {
                Pin::Mode(mode) => {
                    let width = mode.map_or(4000, |mode| mode.width);
                    o.current_mode = o.modes.iter().position(|m| m.width == width);
                }
                Pin::Scale(scale) => o.scale = scale.unwrap_or(2.),
                Pin::Transform(transform) => o.transform = *transform,
                Pin::Position(position) => (o.x, o.y) = position.unwrap_or((0, 0)),
                Pin::Off(off) => o.enabled = !off,
                Pin::Vrr(vrr) => o.vrr_enabled = vrr.is_some(),
            }
            Ok(Applied::Yes)
        }
        fn saved(&self, _: &str) -> Result<Saved> {
            Ok(Saved::default())
        }
        fn persist(&self, _: &str, _: &Pin) -> Result<()> {
            unreachable!("a Reset never saves a single setting")
        }
        fn wait(&self, _: Duration) {}
    }

    impl Store for Fake {
        fn saved_pins(&self, _: &str) -> Result<Vec<Pin>> {
            Ok(self.store.borrow().clone())
        }
        fn forget(&self, _: &str, expected: &[Pin]) -> Result<bool> {
            if self.cannot_save.get() {
                bail!("disk full");
            }
            if *self.store.borrow() != expected {
                return Ok(false);
            }
            self.store.borrow_mut().clear();
            Ok(true)
        }
    }

    fn mode_and_scale() -> Vec<Pin> {
        vec![Pin::Mode(Some(spec(2000))), Pin::Scale(Some(1.5))]
    }

    #[test]
    fn nothing_is_forgotten_until_it_is_kept() {
        let niri = Fake::new(mode_and_scale());
        let trial = niri.trial();
        assert_eq!(
            niri.a().mode_spec(),
            Some(spec(4000)),
            "the defaults are in use"
        );
        assert_eq!(niri.a().scale, 2.);
        assert_eq!(
            *niri.store.borrow(),
            mode_and_scale(),
            "and the file is as it was"
        );
        assert_eq!(keep(&niri, &trial).unwrap(), Ended::Saved);
        assert!(niri.store.borrow().is_empty());
    }

    #[test]
    fn going_back_sets_every_saved_value_again() {
        let niri = Fake::new(mode_and_scale());
        let trial = niri.trial();
        assert_eq!(go_back(&niri, &trial).unwrap(), Ended::WentBack);
        assert_eq!(niri.a(), output("A", 0));
        assert_eq!(*niri.store.borrow(), mode_and_scale());
    }

    #[test]
    fn a_hand_edit_during_the_countdown_is_left_alone() {
        for end in [keep, go_back] {
            let niri = Fake::new(mode_and_scale());
            let trial = niri.trial();
            let edited = vec![Pin::Scale(Some(1.25))];
            *niri.store.borrow_mut() = edited.clone();
            assert_eq!(end(&niri, &trial).unwrap(), Ended::Replaced);
            assert_eq!(*niri.store.borrow(), edited, "the edit stays");
        }
    }

    #[test]
    fn a_display_unplugged_during_the_countdown_goes_back_when_it_returns() {
        let niri = Fake::new(mode_and_scale());
        let trial = niri.trial();
        niri.outputs.borrow_mut().retain(|o| o.name != "A");
        assert_eq!(go_back(&niri, &trial).unwrap(), Ended::Disconnected);
        assert_eq!(
            *niri.store.borrow(),
            mode_and_scale(),
            "the file never changed"
        );
    }

    #[test]
    fn what_cannot_hide_a_screen_is_reset_at_once() {
        // a position only
        let niri = Fake::new(vec![Pin::Position(Some((2000, 0)))]);
        assert!(matches!(start(&niri, "A").unwrap(), Started::Saved));
        assert!(niri.store.borrow().is_empty());
        // a display that is off turns on, which is always safe
        let niri = Fake::new(vec![Pin::Mode(Some(spec(2000))), Pin::Off(true)]);
        niri.outputs.borrow_mut()[0].enabled = false;
        assert!(matches!(start(&niri, "A").unwrap(), Started::Saved));
        // a display that is not connected has nothing to look at
        let niri = Fake::new(mode_and_scale());
        niri.outputs.borrow_mut().retain(|o| o.name != "A");
        assert!(matches!(start(&niri, "A").unwrap(), Started::Saved));
    }

    #[test]
    fn nothing_saved_is_nothing_to_reset() {
        let niri = Fake::new(Vec::new());
        assert!(matches!(start(&niri, "A").unwrap(), Started::Nothing));
    }

    #[test]
    fn a_refused_default_is_undone_and_reported() {
        let niri = Fake::new(mode_and_scale());
        niri.refuse.set(true);
        assert!(start(&niri, "A").is_err());
        assert_eq!(niri.a(), output("A", 0));
        assert_eq!(*niri.store.borrow(), mode_and_scale());
    }

    #[test]
    fn a_failed_save_on_keep_is_reported() {
        let niri = Fake::new(mode_and_scale());
        let trial = niri.trial();
        niri.cannot_save.set(true);
        assert!(matches!(keep(&niri, &trial).unwrap(), Ended::NotSaved(_)));
    }
}

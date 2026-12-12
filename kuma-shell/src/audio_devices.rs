//! The speakers, headphones and microphones to choose between. Listing
//! them dumps PipeWire's whole graph, so it happens only while quick
//! settings is open.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use kuma_platform::process::timed_output;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Output,
    Input,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: u32,
    pub name: String,
    pub direction: Direction,
    /// The one in use.
    pub current: bool,
}

/// Blocking: call it off the main thread.
pub fn list() -> anyhow::Result<Vec<AudioDevice>> {
    let output = timed_output("wpctl", &["status"], 5)?;
    anyhow::ensure!(output.status.success(), "wpctl status failed");
    Ok(parse(&String::from_utf8_lossy(&output.stdout)))
}

/// Puts choices in order. Each is its own `wpctl`, so two made quickly
/// could finish the wrong way round. They run one at a time, and one is
/// skipped if there is a newer one for the same direction. Shared by
/// every panel, since one can close with a choice still being made.
struct Choices {
    newest: [AtomicU64; 2],
    turn: Mutex<()>,
}

static CHOICES: Choices = Choices::new();

impl Choices {
    const fn new() -> Self {
        Self {
            newest: [AtomicU64::new(0), AtomicU64::new(0)],
            turn: Mutex::new(()),
        }
    }

    /// Note a choice. Call these in the order the choices were made.
    fn note(&self, direction: Direction) -> u64 {
        self.newest[direction as usize].fetch_add(1, Ordering::SeqCst) + 1
    }

    fn make(
        &self,
        direction: Direction,
        number: u64,
        choose: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        if self.newest[direction as usize].load(Ordering::SeqCst) != number {
            return Ok(());
        }
        choose()
    }
}

/// Choose a device to use from now on, unless a newer choice replaces it
/// first. WirePlumber remembers it. Call this as the choice is made, and
/// what it returns off the main thread: that blocks, like `list`.
pub fn choose(id: u32, direction: Direction) -> impl FnOnce() -> anyhow::Result<()> + Send {
    let number = CHOICES.note(direction);
    move || CHOICES.make(direction, number, || set_default(id))
}

fn set_default(id: u32) -> anyhow::Result<()> {
    let output = timed_output("wpctl", &["set-default", &id.to_string()], 5)?;
    anyhow::ensure!(
        output.status.success(),
        "wpctl set-default failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// The sinks and sources in `wpctl status`. The Video block has both
/// too, for cameras.
fn parse(text: &str) -> Vec<AudioDevice> {
    let mut in_audio = false;
    let mut direction = None;
    let mut devices = Vec::new();
    for line in text.lines() {
        if !line.starts_with(' ') {
            in_audio = line.trim() == "Audio";
            direction = None;
            continue;
        }
        // "├─ Sinks:" starts a list, "│  *   57. Speakers [vol: 0.50]"
        // is in one
        let line = line.trim_matches(|c: char| c.is_whitespace() || "├└─│".contains(c));
        if !line.starts_with('*') && line.ends_with(':') {
            direction = match line {
                "Sinks:" => Some(Direction::Output),
                "Sources:" => Some(Direction::Input),
                _ => None,
            };
            continue;
        }
        let Some(direction) = direction.filter(|_| in_audio) else {
            continue;
        };
        let (current, line) = match line.strip_prefix('*') {
            Some(line) => (true, line),
            None => (false, line),
        };
        let Some((id, name)) = line.trim().split_once(". ") else {
            continue;
        };
        let Ok(id) = id.parse() else {
            continue;
        };
        let name = name.rsplit_once("[vol:").map_or(name, |(name, _)| name);
        devices.push(AudioDevice {
            id,
            name: name.trim().to_string(),
            direction,
            current,
        });
    }
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_choice_wins_whichever_runs_first() {
        use Direction::{Input, Output};
        let choices = Choices::new();
        let made = Mutex::new(Vec::new());
        let make = |direction, number, name| {
            let make = || {
                made.lock().unwrap().push(name);
                Ok(())
            };
            choices.make(direction, number, make).unwrap();
        };
        let old = choices.note(Output);
        let mic = choices.note(Input);
        let new = choices.note(Output);
        make(Output, new, "new");
        make(Output, old, "old");
        make(Input, mic, "mic");
        assert_eq!(*made.lock().unwrap(), ["new", "mic"]);
    }

    #[test]
    fn a_choice_waits_for_the_one_being_made() {
        let choices = Choices::new();
        let made = Mutex::new(Vec::new());
        let (started, has_started) = std::sync::mpsc::channel();
        let old = choices.note(Direction::Output);
        std::thread::scope(|scope| {
            let (choices, made) = (&choices, &made);
            scope.spawn(move || {
                choices.make(Direction::Output, old, || {
                    started.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    made.lock().unwrap().push("old");
                    Ok(())
                })
            });
            has_started.recv().unwrap();
            let new = choices.note(Direction::Output);
            choices
                .make(Direction::Output, new, || {
                    made.lock().unwrap().push("new");
                    Ok(())
                })
                .unwrap();
        });
        assert_eq!(*made.lock().unwrap(), ["old", "new"]);
    }

    #[test]
    fn speakers_and_microphones_parse_but_cameras_do_not() {
        let text = "PipeWire 'pipewire-0' [1.6.12]
 └─ Clients:
        33. WirePlumber                         [1.6.12]

Audio
 ├─ Devices:
 │      46. Radeon High Definition Audio Controller [alsa]
 │  
 ├─ Sinks:
 │  *   57. Ryzen HD Audio Controller Analog Stereo [vol: 0.50]
 │      90. Headphones [Kitchen]                [vol: 0.40 MUTED]
 │  
 ├─ Sources:
 │  *   58. Ryzen HD Audio Controller Analog Stereo [vol: 1.00]
 │  
 ├─ Filters:
 │      61. Equalizer                           [Audio/Sink]
 │  
 └─ Streams:
        89. Firefox [firefox]

Video
 ├─ Sources:
 │  *   64. Integrated Camera (V4L2)           
";
        let device = |id, name: &str, direction, current| AudioDevice {
            id,
            name: name.into(),
            direction,
            current,
        };
        let laptop = "Ryzen HD Audio Controller Analog Stereo";
        assert_eq!(
            parse(text),
            [
                device(57, laptop, Direction::Output, true),
                device(90, "Headphones [Kitchen]", Direction::Output, false),
                device(58, laptop, Direction::Input, true),
            ]
        );
        assert!(parse("").is_empty());
    }
}

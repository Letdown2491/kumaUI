//! The speakers, headphones and microphones to choose between. Listing
//! them dumps PipeWire's whole graph, so it happens only while quick
//! settings is open.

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

/// Use a device from now on. WirePlumber remembers the choice.
/// Blocking, like `list`.
pub fn choose(id: u32) -> anyhow::Result<()> {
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
        devices.push(AudioDevice { id, name: name.trim().to_string(), direction, current });
    }
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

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

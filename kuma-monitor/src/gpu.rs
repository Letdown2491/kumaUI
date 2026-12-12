//! Graphics cards, from sysfs (#134). AMD's driver publishes how busy
//! the card is and how much memory it uses. Intel and NVIDIA cards are
//! listed, but not read yet.

use std::path::{Path, PathBuf};

const AMD: &str = "0x1002";
const INTEL: &str = "0x8086";
const NVIDIA: &str = "0x10de";

/// One graphics card this beat.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Gpu {
    pub name: String,
    pub state: State,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum State {
    Reading(Reading),
    /// Switched off to save power. Reading it would wake it.
    Asleep,
    /// A vendor Kamuy doesn't read yet, or a driver that says nothing.
    Unsupported,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Reading {
    pub busy: f32,
    /// Its own memory, used and in all.
    pub vram: Option<(u64, u64)>,
    /// The computer's memory it uses on top, and how much it may use.
    pub shared: Option<(u64, u64)>,
    pub temp: Option<f32>,
    pub fan_rpm: Option<u32>,
    pub watts: Option<f32>,
}

impl Gpu {
    pub(crate) fn reading(&self) -> Option<&Reading> {
        match &self.state {
            State::Reading(reading) => Some(reading),
            _ => None,
        }
    }
}

/// The card doing the most, which is the one worth a headline.
pub(crate) fn busiest(gpus: &[Gpu]) -> Option<(&Gpu, &Reading)> {
    gpus.iter()
        .filter_map(|gpu| gpu.reading().map(|reading| (gpu, reading)))
        .max_by(|a, b| a.1.busy.total_cmp(&b.1.busy))
}

/// The cards found at startup.
pub(crate) struct Gpus(Vec<Device>);

struct Device {
    name: String,
    dir: PathBuf,
    /// Its sensors, for an AMD card.
    hwmon: Option<PathBuf>,
    amd: bool,
}

impl Gpus {
    pub(crate) fn find() -> Self {
        let ids = std::fs::read_to_string("/usr/share/hwdata/pci.ids").unwrap_or_default();
        Self::find_in(Path::new("/sys/class/drm"), &ids)
    }

    fn find_in(drm: &Path, ids: &str) -> Self {
        let mut cards: Vec<(u32, PathBuf)> = std::fs::read_dir(drm)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                // card1, but not its outputs (card1-eDP-1)
                let name = entry.file_name().into_string().ok()?;
                let number = name.strip_prefix("card")?.parse().ok()?;
                Some((number, entry.path().join("device")))
            })
            .collect();
        cards.sort();
        Self(
            cards
                .into_iter()
                .filter_map(|(_, dir)| {
                    let vendor = text(&dir.join("vendor"))?;
                    let brand = match vendor.as_str() {
                        AMD => "AMD",
                        INTEL => "Intel",
                        NVIDIA => "NVIDIA",
                        // a virtual machine's, or a display adapter
                        _ => return None,
                    };
                    let name = text(&dir.join("device"))
                        .and_then(|device| pci_name(ids, &vendor, &device))
                        .unwrap_or_else(|| format!("{brand} GPU"));
                    let hwmon = std::fs::read_dir(dir.join("hwmon"))
                        .ok()
                        .and_then(|mut entries| entries.next()?.ok())
                        .map(|entry| entry.path());
                    Some(Device {
                        name,
                        dir,
                        hwmon,
                        amd: vendor == AMD,
                    })
                })
                .collect(),
        )
    }

    pub(crate) fn read(&self) -> Vec<Gpu> {
        self.0
            .iter()
            .map(|device| Gpu {
                name: device.name.clone(),
                state: device.state(),
            })
            .collect()
    }
}

impl Device {
    fn state(&self) -> State {
        // checked first, since any other read wakes a sleeping card
        let power = text(&self.dir.join("power/runtime_status"));
        if matches!(power.as_deref(), Some("suspended" | "suspending")) {
            return State::Asleep;
        }
        if !self.amd {
            return State::Unsupported;
        }
        let number = |file: &str| text(&self.dir.join(file))?.parse::<u64>().ok();
        let Some(busy) = number("gpu_busy_percent") else {
            return State::Unsupported;
        };
        let pool = |kind: &str| {
            let total = number(&format!("mem_info_{kind}_total")).filter(|total| *total > 0)?;
            Some((number(&format!("mem_info_{kind}_used"))?.min(total), total))
        };
        let sensor = |file: &str| {
            let dir = self.hwmon.as_ref()?;
            text(&dir.join(file))?.parse::<f32>().ok()
        };
        State::Reading(Reading {
            busy: (busy as f32).clamp(0., 100.),
            vram: pool("vram"),
            shared: pool("gtt"),
            temp: sensor("temp1_input").map(|milli| milli / 1000.),
            fan_rpm: sensor("fan1_input").map(|rpm| rpm as u32),
            // which of the two a card has depends on its age
            watts: sensor("power1_average")
                .or_else(|| sensor("power1_input"))
                .map(|micro| micro / 1_000_000.),
        })
    }
}

fn text(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// A device's name from the system's pci.ids: the part in brackets when
/// there is one, which is what it is sold as ("Radeon 660M / 680M",
/// where the rest is the chip's code name).
fn pci_name(ids: &str, vendor: &str, device: &str) -> Option<String> {
    let vendor = vendor.strip_prefix("0x")?;
    let device = device.strip_prefix("0x")?;
    let mut lines = ids
        .lines()
        .skip_while(|line| {
            !line
                .strip_prefix(vendor)
                .is_some_and(|rest| rest.starts_with(' '))
        })
        .skip(1)
        .take_while(|line| line.starts_with('\t') || line.starts_with('#') || line.is_empty());
    let name = lines.find_map(|line| {
        line.strip_prefix('\t')?
            .strip_prefix(device)?
            .strip_prefix(' ')
    })?;
    let name = name.trim();
    let sold_as = name
        .rsplit_once('[')
        .and_then(|(_, rest)| rest.strip_suffix(']'));
    Some(sold_as.unwrap_or(name).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDS: &str = "# comment\n1001  Other\n\t1681  Wrong vendor\n1002  AMD\n\t1681  Rembrandt [Radeon 660M / 680M]\n\t\t1681 0001  Subsystem\n\t73bf  Navi 21\n8086  Intel\n\t9a49  Iris [Xe]\n";

    #[test]
    fn a_card_is_named_as_it_is_sold() {
        let name = |vendor, device| pci_name(IDS, vendor, device);
        assert_eq!(
            name("0x1002", "0x1681").as_deref(),
            Some("Radeon 660M / 680M")
        );
        assert_eq!(name("0x1002", "0x73bf").as_deref(), Some("Navi 21"));
        assert_eq!(name("0x1002", "0x9a49"), None, "another vendor's");
        assert_eq!(name("0x1002", "0xffff"), None);
        assert_eq!(pci_name("", "0x1002", "0x1681"), None);
    }

    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("kuma-gpu-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn write(&self, card: &str, files: &[(&str, &str)]) {
            for (file, text) in files {
                let path = self.0.join(card).join("device").join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, format!("{text}\n")).unwrap();
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn each_card_says_what_it_can() {
        let tree = Tree::new("states");
        tree.write(
            "card1",
            &[
                ("vendor", AMD),
                ("device", "0x1681"),
                ("gpu_busy_percent", "37"),
                ("mem_info_vram_used", "900"),
                ("mem_info_vram_total", "1000"),
                ("mem_info_gtt_used", "5"),
                ("mem_info_gtt_total", "0"),
                ("hwmon/hwmon6/temp1_input", "67000"),
                ("hwmon/hwmon6/power1_input", "19500000"),
                ("power/runtime_status", "active"),
            ],
        );
        tree.write(
            "card2",
            &[
                ("vendor", AMD),
                ("device", "0xffff"),
                ("gpu_busy_percent", "99"),
                ("power/runtime_status", "suspended"),
            ],
        );
        tree.write("card0", &[("vendor", NVIDIA), ("device", "0x2684")]);
        // a virtual machine's card, and an output of card1
        tree.write("card3", &[("vendor", "0x1af4")]);
        std::fs::create_dir_all(tree.0.join("card1-eDP-1")).unwrap();

        let gpus = Gpus::find_in(&tree.0, IDS).read();
        let names: Vec<&str> = gpus.iter().map(|gpu| gpu.name.as_str()).collect();
        assert_eq!(names, ["NVIDIA GPU", "Radeon 660M / 680M", "AMD GPU"]);
        assert_eq!(gpus[0].state, State::Unsupported);
        assert_eq!(gpus[2].state, State::Asleep);
        let reading = gpus[1].reading().unwrap();
        assert_eq!(reading.busy, 37.);
        assert_eq!(reading.vram, Some((900, 1000)));
        assert_eq!(reading.shared, None, "no pool of that kind");
        assert_eq!(reading.temp, Some(67.));
        assert_eq!(reading.fan_rpm, None);
        assert_eq!(reading.watts, Some(19.5));
        assert_eq!(busiest(&gpus).unwrap().0.name, "Radeon 660M / 680M");
        assert!(
            Gpus::find_in(&tree.0.join("missing"), IDS)
                .read()
                .is_empty()
        );
    }
}

//! The laptop's batteries, read from /sys/class/power_supply: what the
//! shell's battery widget and Kamuy's battery card both show. Batteries
//! in mice, keyboards and headsets live in the same place with
//! `scope=Device`, and are left out.
//!
//! The kernel speaks in one of two units: energy (µWh, with power in µW)
//! or charge (µAh, with current in µA). Charge is turned into energy with
//! the battery's voltage, so everything here is in watt-hours and watts.

use std::path::Path;

/// What the battery is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    Charging,
    Discharging,
    Full,
    /// Plugged in but not charging, usually because a charge limit is
    /// holding it below full. The kernel calls this "Not charging",
    /// which reads like a fault, so it is named for what it means.
    PluggedIn,
    #[default]
    Unknown,
}

impl State {
    fn parse(status: &str) -> Self {
        match status.trim() {
            "Charging" => State::Charging,
            "Discharging" => State::Discharging,
            "Full" => State::Full,
            "Not charging" => State::PluggedIn,
            _ => State::Unknown,
        }
    }

    /// Whether the computer is running on its battery.
    pub fn on_battery(self) -> bool {
        self == State::Discharging
    }
}

/// One battery, as its sysfs directory describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Battery {
    /// The directory's name, such as BAT0.
    pub name: String,
    pub state: State,
    /// 0 to 100, as the kernel reports it.
    pub percent: u8,
    /// What it holds now, and when full, in watt-hours.
    pub energy_now: Option<f64>,
    pub energy_full: Option<f64>,
    /// What it held when full, when new.
    pub energy_design: Option<f64>,
    /// The power going in or out, in watts, always positive. The state
    /// says which way. Zero while plugged in and not charging.
    pub power: Option<f64>,
    pub cycles: Option<u32>,
    /// The charge limit, as a percentage, if the laptop reports one.
    pub limit: Option<u8>,
    /// Such as Li-ion or Li-poly.
    pub technology: Option<String>,
    pub model: Option<String>,
    pub maker: Option<String>,
}

impl Battery {
    /// How much of its new capacity it still holds when full, 0 to 100.
    pub fn health(&self) -> Option<f64> {
        let (full, design) = (self.energy_full?, self.energy_design?);
        (design > 0.).then(|| 100. * full / design)
    }
}

/// Reads one supply's fields with `field`, which answers a file's text.
/// None for a supply that is not a laptop battery, or one that does not
/// report its charge.
pub fn parse(name: &str, field: impl Fn(&str) -> Option<String>) -> Option<Battery> {
    if field("type")?.trim() != "Battery" {
        return None;
    }
    if field("scope").is_some_and(|scope| scope.trim() == "Device") {
        return None;
    }
    let number = |file: &str| field(file).and_then(|text| text.trim().parse::<i64>().ok());
    let text = |file: &str| {
        field(file)
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    };
    // µWh and µW to Wh and W
    let micro = |value: i64| value.unsigned_abs() as f64 / 1e6;
    // µAh times µV to Wh, and µA times µV to W
    let volts = number("voltage_min_design")
        .or(number("voltage_now"))
        .map(micro);
    let from_charge = |file: &str| Some(micro(number(file)?) * volts?);

    let energy =
        |energy: &str, charge: &str| number(energy).map(micro).or_else(|| from_charge(charge));
    let energy_now = energy("energy_now", "charge_now");
    let energy_full = energy("energy_full", "charge_full");
    let power = number("power_now")
        .map(micro)
        .or_else(|| Some(micro(number("current_now")?) * micro(number("voltage_now")?)));
    let percent = match number("capacity") {
        Some(percent) => percent.clamp(0, 100) as u8,
        None => {
            let (now, full) = (energy_now?, energy_full?);
            if full <= 0. {
                return None;
            }
            (100. * now / full).round().clamp(0., 100.) as u8
        }
    };
    Some(Battery {
        name: name.to_string(),
        state: field("status")
            .map(|status| State::parse(&status))
            .unwrap_or_default(),
        percent,
        energy_now,
        energy_full,
        energy_design: energy("energy_full_design", "charge_full_design"),
        power,
        cycles: number("cycle_count")
            .and_then(|cycles| u32::try_from(cycles).ok())
            .filter(|cycles| *cycles > 0),
        limit: number("charge_control_end_threshold")
            .and_then(|limit| u8::try_from(limit).ok())
            .filter(|limit| (1..100).contains(limit)),
        technology: text("technology").filter(|technology| technology != "Unknown"),
        model: text("model_name"),
        maker: text("manufacturer"),
    })
}

/// Every laptop battery, by name.
pub fn read() -> Vec<Battery> {
    read_in(Path::new("/sys/class/power_supply"))
}

pub fn read_in(root: &Path) -> Vec<Battery> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut batteries: Vec<Battery> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let dir = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            parse(&name, |file| std::fs::read_to_string(dir.join(file)).ok())
        })
        .collect();
    batteries.sort_by(|a, b| a.name.cmp(&b.name));
    batteries
}

/// All the batteries as one: what a laptop with two shows on its card.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Total {
    pub state: State,
    pub percent: u8,
    pub energy_now: Option<f64>,
    pub energy_full: Option<f64>,
    pub power: Option<f64>,
}

/// None without a battery.
pub fn total(batteries: &[Battery]) -> Option<Total> {
    let first = batteries.first()?;
    if batteries.len() == 1 {
        return Some(Total {
            state: first.state,
            percent: first.percent,
            energy_now: first.energy_now,
            energy_full: first.energy_full,
            power: first.power,
        });
    }
    let sum = |field: fn(&Battery) -> Option<f64>| batteries.iter().map(field).sum::<Option<f64>>();
    let (energy_now, energy_full) = (sum(|b| b.energy_now), sum(|b| b.energy_full));
    let percent = match (energy_now, energy_full) {
        (Some(now), Some(full)) if full > 0. => (100. * now / full).round().clamp(0., 100.) as u8,
        _ => {
            (batteries.iter().map(|b| u32::from(b.percent)).sum::<u32>() / batteries.len() as u32)
                as u8
        }
    };
    let any = |state| batteries.iter().any(|b| b.state == state);
    let state = if any(State::Discharging) {
        State::Discharging
    } else if any(State::Charging) {
        State::Charging
    } else if batteries.iter().all(|b| b.state == State::Full) {
        State::Full
    } else if any(State::PluggedIn) || any(State::Full) {
        State::PluggedIn
    } else {
        State::Unknown
    };
    Some(Total {
        state,
        percent,
        energy_now,
        energy_full,
        power: sum(|b| b.power),
    })
}

/// Seconds until empty while on battery, or until full while charging,
/// at `power` watts. None when it cannot be known: no energy figures, or
/// no power flowing.
pub fn seconds_left(total: &Total, power: f64) -> Option<f64> {
    if power < 0.1 {
        return None;
    }
    let hours = match total.state {
        State::Discharging => total.energy_now? / power,
        State::Charging => (total.energy_full? - total.energy_now?).max(0.) / power,
        _ => return None,
    };
    Some(hours * 3600.)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn supply(fields: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let fields: HashMap<String, String> = fields
            .iter()
            .map(|(k, v)| (k.to_string(), format!("{v}\n")))
            .collect();
        move |file| fields.get(file).cloned()
    }

    /// This laptop's BAT0, as the kernel showed it on 2026-12-04.
    fn held_at_a_limit() -> Battery {
        parse(
            "BAT0",
            supply(&[
                ("type", "Battery"),
                ("status", "Not charging"),
                ("capacity", "75"),
                ("energy_now", "29680000"),
                ("energy_full", "39700000"),
                ("energy_full_design", "45000000"),
                ("power_now", "0"),
                ("voltage_now", "12236000"),
                ("cycle_count", "184"),
                ("technology", "Li-poly"),
                ("model_name", "L22D3PE0"),
                ("manufacturer", "Sunwoda"),
            ]),
        )
        .unwrap()
    }

    #[test]
    fn an_energy_battery_reads_in_watt_hours() {
        let battery = held_at_a_limit();
        assert_eq!(battery.state, State::PluggedIn);
        assert_eq!(battery.percent, 75);
        assert_eq!(battery.energy_now, Some(29.68));
        assert_eq!(battery.energy_full, Some(39.7));
        assert_eq!(battery.power, Some(0.));
        assert_eq!(battery.cycles, Some(184));
        assert_eq!(battery.health().map(|h| h.round()), Some(88.));
        assert_eq!(battery.technology.as_deref(), Some("Li-poly"));
        assert_eq!(battery.limit, None);
    }

    #[test]
    fn a_charge_battery_is_turned_into_energy() {
        let battery = parse(
            "BAT1",
            supply(&[
                ("type", "Battery"),
                ("status", "Discharging"),
                ("capacity", "50"),
                ("charge_now", "2000000"),
                ("charge_full", "4000000"),
                ("charge_full_design", "5000000"),
                ("current_now", "-1000000"),
                ("voltage_now", "11000000"),
                ("voltage_min_design", "10000000"),
                ("charge_control_end_threshold", "80"),
            ]),
        )
        .unwrap();
        // charge at the design voltage: 2 Ah at 10 V
        assert_eq!(battery.energy_now, Some(20.));
        assert_eq!(battery.energy_full, Some(40.));
        assert_eq!(battery.energy_design, Some(50.));
        // the current, signed by some drivers, at the present voltage
        assert_eq!(battery.power, Some(11.));
        assert_eq!(battery.limit, Some(80));
        assert!(battery.state.on_battery());
    }

    #[test]
    fn only_laptop_batteries_count() {
        let mouse = supply(&[("type", "Battery"), ("scope", "Device"), ("capacity", "40")]);
        assert_eq!(parse("hidpp_battery_0", mouse), None);
        let charger = supply(&[("type", "Mains"), ("online", "1")]);
        assert_eq!(parse("ADP1", charger), None);
        let system = supply(&[("type", "Battery"), ("scope", "System"), ("capacity", "40")]);
        assert_eq!(parse("BAT0", system).map(|b| b.percent), Some(40));
        // no charge to show
        assert_eq!(parse("BAT0", supply(&[("type", "Battery")])), None);
    }

    #[test]
    fn two_batteries_add_up_by_energy() {
        let full = Battery {
            name: "BAT0".into(),
            state: State::Full,
            percent: 100,
            energy_now: Some(20.),
            energy_full: Some(20.),
            power: Some(0.),
            ..Battery::default()
        };
        let draining = Battery {
            name: "BAT1".into(),
            state: State::Discharging,
            percent: 25,
            energy_now: Some(15.),
            energy_full: Some(60.),
            power: Some(9.),
            ..Battery::default()
        };
        let both = total(&[full, draining]).unwrap();
        // 35 of 80 Wh, not the average of 100 and 25
        assert_eq!(both.percent, 44);
        assert_eq!(both.state, State::Discharging);
        assert_eq!(both.power, Some(9.));
        assert_eq!(total(&[]), None);
    }

    #[test]
    fn the_time_left_needs_power_flowing() {
        let mut battery = Total {
            state: State::Discharging,
            percent: 50,
            energy_now: Some(20.),
            energy_full: Some(40.),
            power: Some(10.),
        };
        assert_eq!(seconds_left(&battery, 10.), Some(7200.));
        battery.state = State::Charging;
        assert_eq!(seconds_left(&battery, 20.), Some(3600.));
        assert_eq!(seconds_left(&battery, 0.), None);
        battery.state = State::PluggedIn;
        assert_eq!(seconds_left(&battery, 10.), None);
    }

    #[test]
    fn the_real_supplies_read_without_panicking() {
        // whatever this machine has, or nothing
        let batteries = read();
        assert!(batteries.iter().all(|b| b.percent <= 100));
    }
}

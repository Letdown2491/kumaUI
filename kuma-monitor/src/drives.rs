//! The drives' health (#191), from udisks2 over D-Bus. It keeps what
//! the drives report about themselves and refreshes it on its own, so
//! reading it costs the drives nothing and needs no password. Starting
//! a self-test is the one thing here that acts, and udisks2 asks for
//! the password for it.

use std::collections::HashMap;
use std::time::Duration;

use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const SERVICE: &str = "org.freedesktop.UDisks2";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const NVME: &str = "org.freedesktop.UDisks2.NVMe.Controller";
const ATA: &str = "org.freedesktop.UDisks2.Drive.Ata";

type Dict = HashMap<String, OwnedValue>;
type Interfaces = HashMap<String, Dict>;

/// Which kind of drive it is: each has its own interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Nvme,
    Ata,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Drive {
    pub path: String,
    pub name: String,
    /// None for a drive that doesn't report its health, such as most
    /// USB ones and a virtual machine's.
    pub report: Option<Report>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Report {
    pub kind: Kind,
    /// What is wrong, in plain words. Empty when healthy.
    pub problems: Vec<String>,
    /// How much of its rated writes an SSD has used, in percent. It can
    /// pass 100: the rating is an estimate.
    pub worn: Option<u8>,
    pub temp: Option<f32>,
    pub hours: Option<u64>,
    pub test: Test,
}

/// The drive's self-test.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Test {
    Never,
    Running {
        left: Option<u8>,
    },
    Passed,
    Failed,
    /// Stopped before it finished.
    Unfinished,
}

/// Every drive udisks2 knows, except optical and empty ones.
pub(crate) fn read() -> zbus::Result<Vec<Drive>> {
    let bus = bus(Duration::from_secs(10))?;
    let objects: HashMap<OwnedObjectPath, Interfaces> = bus
        .call_method(
            Some(SERVICE),
            "/org/freedesktop/UDisks2",
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )?
        .body()
        .deserialize()?;
    let mut drives: Vec<Drive> = objects
        .iter()
        .filter_map(|(path, interfaces)| {
            let worn = interfaces
                .contains_key(NVME)
                .then(|| nvme_worn(&bus, path))
                .flatten();
            drive(path.as_str(), interfaces, worn)
        })
        .collect();
    drives.sort_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
    Ok(drives)
}

/// Wear is not among an NVMe drive's properties, only its attributes.
fn nvme_worn(bus: &zbus::blocking::Connection, path: &OwnedObjectPath) -> Option<u8> {
    let options: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
    let reply = bus
        .call_method(
            Some(SERVICE),
            path,
            Some(NVME),
            "SmartGetAttributes",
            &(options,),
        )
        .ok()?;
    let attributes: Dict = reply.body().deserialize().ok()?;
    get(&attributes, "percent_used")
}

/// Start the short self-test, which takes a few minutes. Blocking: it
/// answers once the password is given and the test has begun. Ok(false)
/// means the password was not given.
pub(crate) fn start_test(path: &str, kind: Kind) -> Result<bool, String> {
    let interface = match kind {
        Kind::Nvme => NVME,
        Kind::Ata => ATA,
    };
    let options: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
    let started = bus(Duration::from_secs(5 * 60)).and_then(|bus| {
        bus.call_method(
            Some(SERVICE),
            path,
            Some(interface),
            "SmartSelftestStart",
            &("short", options),
        )
    });
    match started {
        Ok(_) => Ok(true),
        Err(zbus::Error::MethodError(name, words, _)) => {
            if name.as_str().contains(".Error.NotAuthorized") {
                Ok(false)
            } else {
                Err(words.unwrap_or_else(|| name.to_string()))
            }
        }
        Err(err) => Err(err.to_string()),
    }
}

/// The system bus, with a limit on each answer.
fn bus(limit: Duration) -> zbus::Result<zbus::blocking::Connection> {
    zbus::blocking::connection::Builder::system()?
        .method_timeout(limit)
        .build()
}

fn get<'a, T>(dict: &'a Dict, key: &str) -> Option<T>
where
    T: TryFrom<&'a zbus::zvariant::Value<'a>>,
{
    T::try_from(dict.get(key)?).ok()
}

fn words(dict: &Dict, key: &str) -> String {
    get::<&str>(dict, key)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn drive(path: &str, interfaces: &Interfaces, worn: Option<u8>) -> Option<Drive> {
    let about = interfaces.get(DRIVE)?;
    let yes = |key: &str| get::<bool>(about, key) == Some(true);
    if yes("Optical") || !yes("MediaAvailable") {
        return None;
    }
    let name = format!("{} {}", words(about, "Vendor"), words(about, "Model"));
    let name = match name.trim() {
        "" => "Unnamed drive".to_string(),
        name => name.to_string(),
    };
    let report = match (interfaces.get(NVME), interfaces.get(ATA)) {
        (Some(nvme), _) => nvme_report(nvme, worn),
        (None, Some(ata)) => ata_report(ata),
        (None, None) => None,
    };
    Some(Drive {
        path: path.to_string(),
        name,
        report,
    })
}

/// Zero means udisks2 has not read the drive's health.
fn was_read(dict: &Dict) -> bool {
    get::<u64>(dict, "SmartUpdated").is_some_and(|at| at > 0)
}

fn nvme_report(nvme: &Dict, worn: Option<u8>) -> Option<Report> {
    if !was_read(nvme) {
        return None;
    }
    let warnings: Vec<String> = nvme
        .get("SmartCriticalWarning")
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| Vec::<String>::try_from(value).ok())
        .unwrap_or_default();
    let test = test(nvme);
    let mut problems: Vec<String> = warnings.iter().map(|word| nvme_problem(word)).collect();
    problems.extend(failed_test(&test));
    Some(Report {
        kind: Kind::Nvme,
        problems,
        worn,
        temp: get::<u16>(nvme, "SmartTemperature").and_then(|kelvin| celsius(kelvin.into())),
        hours: get::<u64>(nvme, "SmartPowerOnHours"),
        test,
    })
}

/// A critical warning, as udisks2 names it.
fn nvme_problem(warning: &str) -> String {
    match warning {
        "spare" => "It is running out of spare space. Back it up and plan to replace it.",
        "temperature" => "It is too hot, or too cold.",
        "degraded" => "It has become unreliable. Back it up now.",
        "readonly" => "It has stopped accepting writes. Back it up now.",
        "volatile_mem" => "The backup power for its cache has failed.",
        "pmr_readonly" => "Part of its memory has stopped accepting writes.",
        other => return format!("It reports a critical warning: {other}."),
    }
    .to_string()
}

fn ata_report(ata: &Dict) -> Option<Report> {
    if get::<bool>(ata, "SmartEnabled") != Some(true) || !was_read(ata) {
        return None;
    }
    let test = test(ata);
    let mut problems = Vec::new();
    if get::<bool>(ata, "SmartFailing") == Some(true) {
        problems.push("It expects to fail soon. Back it up now.".to_string());
    }
    if let Some(bad) = get::<i64>(ata, "SmartNumBadSectors").filter(|bad| *bad > 0) {
        let noun = if bad == 1 { "sector" } else { "sectors" };
        problems.push(format!("It has {bad} bad {noun}."));
    }
    problems.extend(failed_test(&test));
    Some(Report {
        kind: Kind::Ata,
        problems,
        worn: None,
        temp: get::<f64>(ata, "SmartTemperature").and_then(celsius),
        hours: get::<u64>(ata, "SmartPowerOnSeconds")
            .filter(|secs| *secs > 0)
            .map(|secs| secs / 3600),
        test,
    })
}

/// Both kinds report kelvin, with 0 for unknown.
fn celsius(kelvin: f64) -> Option<f32> {
    (kelvin > 0.).then_some((kelvin - 273.15) as f32)
}

fn test(dict: &Dict) -> Test {
    let status = words(dict, "SmartSelftestStatus");
    match status.as_str() {
        "" => Test::Never,
        "success" => Test::Passed,
        "inprogress" => Test::Running {
            left: get::<i32>(dict, "SmartSelftestPercentRemaining")
                .and_then(|left| u8::try_from(left).ok())
                .filter(|left| *left <= 100),
        },
        // what went wrong with the drive, in either kind's words; the
        // rest (aborted, interrupted, ctrl_reset) say the test stopped
        "fatal" | "fatal_error" | "unknown_seg_fail" | "known_seg_fail" => Test::Failed,
        other if other.starts_with("error_") => Test::Failed,
        _ => Test::Unfinished,
    }
}

fn failed_test(test: &Test) -> Option<String> {
    (*test == Test::Failed).then(|| "Its last self-test failed. Back it up now.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn dict(pairs: Vec<(&str, Value<'static>)>) -> Dict {
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), OwnedValue::try_from(value).unwrap()))
            .collect()
    }

    fn about(model: &'static str) -> Dict {
        dict(vec![
            ("Vendor", "".into()),
            ("Model", model.into()),
            ("Optical", false.into()),
            ("MediaAvailable", true.into()),
        ])
    }

    fn read_one(extra: Option<(&str, Dict)>) -> Drive {
        let mut interfaces = Interfaces::from([(DRIVE.to_string(), about("Bear 512"))]);
        interfaces.extend(extra.map(|(name, dict)| (name.to_string(), dict)));
        drive("/drives/bear", &interfaces, Some(9)).unwrap()
    }

    #[test]
    fn an_nvme_drive_reports_its_health() {
        let nvme = |warnings: Vec<&'static str>, status: &'static str, left: i32| {
            dict(vec![
                ("SmartUpdated", 1_797_113_231_u64.into()),
                ("SmartCriticalWarning", warnings.into()),
                ("SmartTemperature", 325_u16.into()),
                ("SmartPowerOnHours", 4574_u64.into()),
                ("SmartSelftestStatus", status.into()),
                ("SmartSelftestPercentRemaining", left.into()),
            ])
        };
        let healthy = read_one(Some((NVME, nvme(vec![], "success", -1))));
        assert_eq!(healthy.name, "Bear 512");
        let report = healthy.report.unwrap();
        assert!(report.problems.is_empty());
        assert_eq!(report.worn, Some(9));
        assert_eq!(report.temp.unwrap().round(), 52.);
        assert_eq!(report.hours, Some(4574));
        assert_eq!(report.test, Test::Passed);

        let report = read_one(Some((
            NVME,
            nvme(vec!["readonly", "new_thing"], "known_seg_fail", -1),
        )))
        .report
        .unwrap();
        assert_eq!(report.problems.len(), 3, "{:?}", report.problems);
        assert!(report.problems[0].contains("stopped accepting writes"));
        assert!(report.problems[1].contains("new_thing"));
        assert!(report.problems[2].contains("self-test failed"));

        let testing = read_one(Some((NVME, nvme(vec![], "inprogress", 40))));
        assert_eq!(
            testing.report.unwrap().test,
            Test::Running { left: Some(40) }
        );
        let stopped = read_one(Some((NVME, nvme(vec![], "ctrl_reset", -1))));
        let report = stopped.report.unwrap();
        assert_eq!(report.test, Test::Unfinished);
        assert!(report.problems.is_empty(), "stopping a test is no fault");
    }

    #[test]
    fn a_sata_drive_reports_its_health() {
        let ata = |enabled: bool, failing: bool, bad: i64| {
            dict(vec![
                ("SmartEnabled", enabled.into()),
                ("SmartUpdated", 1_u64.into()),
                ("SmartFailing", failing.into()),
                ("SmartNumBadSectors", bad.into()),
                ("SmartTemperature", 0_f64.into()),
                ("SmartPowerOnSeconds", 7200_u64.into()),
                ("SmartSelftestStatus", "".into()),
            ])
        };
        let report = read_one(Some((ATA, ata(true, false, -1)))).report.unwrap();
        assert!(report.problems.is_empty());
        assert_eq!(report.worn, None);
        assert_eq!(report.temp, None, "unknown, not -273");
        assert_eq!(report.hours, Some(2));
        assert_eq!(report.test, Test::Never);
        let report = read_one(Some((ATA, ata(true, true, 1)))).report.unwrap();
        assert_eq!(report.problems.len(), 2);
        assert!(report.problems[1].contains("1 bad sector."));
        assert_eq!(read_one(Some((ATA, ata(false, true, 1)))).report, None);
    }

    #[test]
    fn a_drive_that_says_nothing_is_listed_and_an_empty_one_is_not() {
        assert_eq!(read_one(None).report, None);
        // udisks2 has not read it yet
        let unread = dict(vec![("SmartUpdated", 0_u64.into())]);
        assert_eq!(read_one(Some((NVME, unread))).report, None);
        let mut reader = about("Card reader");
        reader.extend(dict(vec![("MediaAvailable", false.into())]));
        let interfaces = Interfaces::from([(DRIVE.to_string(), reader)]);
        assert_eq!(drive("/drives/reader", &interfaces, None), None);
        assert_eq!(drive("/block/sda", &Interfaces::new(), None), None);
    }
}

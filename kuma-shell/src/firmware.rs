//! Firmware updates from fwupd (#187), for the Updates panel's third
//! section. The list is read from fwupd over D-Bus
//! (`org.freedesktop.fwupd`): each updatable device and the newest
//! release fwupd offers for it. An install runs `fwupdmgr update` for
//! one device under `pkexec`, like kuma's actions, so this shell's
//! password card asks; fwupdmgr downloads and checks the file and hands
//! it to the daemon, and the progress is read back over D-Bus.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::Duration;

use zbus::zvariant::OwnedValue;

/// fwupd's device flags, as its D-Bus API numbers them.
const FLAG_UPDATABLE: u64 = 1 << 1;
const FLAG_NEEDS_REBOOT: u64 = 1 << 8;
const FLAG_NEEDS_SHUTDOWN: u64 = 1 << 17;
/// fwupd's update state for a device whose new firmware waits for the
/// restart.
const STATE_NEEDS_REBOOT: u32 = 4;
/// Metadata older than this reads as stale: fwupd's refresh timer runs
/// daily, so a month means it stopped.
const METADATA_STALE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A large capsule or a slow device takes minutes, never an hour. Past
/// this the panel says the install is taking too long. Nothing is
/// stopped (see `APPLY_EXPECTED` in updates.rs).
pub const INSTALL_EXPECTED: Duration = Duration::from_secs(45 * 60);

type Dict = HashMap<String, OwnedValue>;

/// A device with an update fwupd offers.
#[derive(Clone, Debug, PartialEq)]
pub struct FirmwareUpdate {
    pub device_id: String,
    pub name: String,
    pub current: String,
    pub new: String,
    /// The release's vendor, for the confirmation ("from Samsung").
    pub vendor: Option<String>,
    /// The new firmware is used only after a restart (or a shutdown).
    pub needs_restart: bool,
    /// What kind of device it is, for its icon.
    pub kind: DeviceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    System,
    Storage,
    Other,
}

/// One answer from fwupd.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FirmwareList {
    pub updates: Vec<FirmwareUpdate>,
    /// Every device fwupd can update, for "4 devices up to date". Empty
    /// means fwupd supports nothing here, and the section hides.
    pub devices: Vec<String>,
    /// Devices whose installed firmware waits for the restart.
    pub pending_restart: Vec<String>,
    /// Why the list may be out of date, said instead of trusting it.
    pub stale: Option<String>,
}

fn string(dict: &Dict, key: &str) -> Option<String> {
    dict.get(key)
        .and_then(|value| value.downcast_ref::<&str>().ok().map(str::to_string))
        .or_else(|| {
            dict.get(key)
                .and_then(|value| value.downcast_ref::<String>().ok())
        })
        .filter(|text| !text.is_empty())
}

fn number(dict: &Dict, key: &str) -> Option<u64> {
    let value = dict.get(key)?;
    value
        .downcast_ref::<u64>()
        .ok()
        .or_else(|| value.downcast_ref::<u32>().ok().map(u64::from))
}

fn kind_of(plugin: Option<&str>) -> DeviceKind {
    match plugin.unwrap_or_default() {
        "nvme" | "ata" | "scsi" | "emmc" => DeviceKind::Storage,
        plugin if plugin.starts_with("uefi") || plugin == "tpm" => DeviceKind::System,
        _ => DeviceKind::Other,
    }
}

/// What a device reports, reduced to what the panel needs: the parts
/// that come from a D-Bus dict, kept apart from the bus for the tests.
#[derive(Clone, Debug, PartialEq)]
struct Device {
    id: String,
    name: String,
    version: String,
    flags: u64,
    update_state: u32,
    plugin: Option<String>,
}

fn device(dict: &Dict) -> Option<Device> {
    Some(Device {
        id: string(dict, "DeviceId")?,
        name: string(dict, "Name").unwrap_or_else(|| "Unknown device".into()),
        version: string(dict, "Version").unwrap_or_default(),
        flags: number(dict, "Flags").unwrap_or(0),
        update_state: number(dict, "UpdateState").unwrap_or(0) as u32,
        plugin: string(dict, "Plugin"),
    })
}

/// A remote's metadata age, in words, when it is too old to trust.
fn staleness(remotes: &[(bool, bool, Option<u64>)], now: u64) -> Option<String> {
    // (enabled, downloads metadata, modified)
    let downloads: Vec<_> = remotes
        .iter()
        .filter(|(enabled, download, _)| *enabled && *download)
        .collect();
    if downloads.is_empty() {
        // only local sources: nothing to go stale, and nothing new to
        // find either, which the up-to-date line must not hide
        return Some(
            "No online firmware source is enabled in fwupd, so new releases can't be found.".into(),
        );
    }
    let newest = downloads
        .iter()
        .filter_map(|(_, _, modified)| *modified)
        // fwupd uses all ones for "never"
        .filter(|&modified| modified != u64::MAX && modified > 0)
        .max();
    match newest {
        None => Some("fwupd hasn't downloaded its list of firmware yet.".into()),
        Some(modified) if now.saturating_sub(modified) > METADATA_STALE.as_secs() => Some(format!(
            "fwupd's list of firmware is {} days old.",
            now.saturating_sub(modified) / 86_400
        )),
        Some(_) => None,
    }
}

/// Build the panel's list from the devices and, for each updatable
/// one, the upgrades fwupd offers (newest first, as fwupd sorts them).
fn assemble(devices: Vec<Device>, mut upgrades: impl FnMut(&str) -> Option<Dict>) -> FirmwareList {
    let mut list = FirmwareList::default();
    for device in devices {
        if device.flags & FLAG_UPDATABLE == 0 {
            continue;
        }
        if device.update_state == STATE_NEEDS_REBOOT {
            list.pending_restart.push(device.name.clone());
        }
        list.devices.push(device.name.clone());
        let Some(release) = upgrades(&device.id) else {
            continue;
        };
        let Some(new) = string(&release, "Version") else {
            continue;
        };
        list.updates.push(FirmwareUpdate {
            device_id: device.id.clone(),
            name: device.name.clone(),
            current: device.version.clone(),
            new,
            vendor: string(&release, "Vendor"),
            needs_restart: device.flags & (FLAG_NEEDS_REBOOT | FLAG_NEEDS_SHUTDOWN) != 0,
            kind: kind_of(device.plugin.as_deref()),
        });
    }
    list
}

/// The system bus, with a limit on each answer: a hung fwupd must not
/// hang the check, or the install's progress and its time limit.
fn bus(limit: Duration) -> Result<zbus::blocking::Connection, String> {
    zbus::blocking::connection::Builder::system()
        .and_then(|builder| builder.method_timeout(limit).build())
        .map_err(|err| format!("no system bus: {err}"))
}

fn proxy(conn: &zbus::blocking::Connection) -> Result<zbus::blocking::Proxy<'static>, String> {
    zbus::blocking::Proxy::new(conn, "org.freedesktop.fwupd", "/", "org.freedesktop.fwupd")
        .map_err(|err| format!("fwupd isn't reachable: {err}"))
}

/// Ask fwupd what it can update. Blocking: the caller runs it in the
/// background. An error means the check failed, never "no updates".
pub fn check() -> Result<FirmwareList, String> {
    let conn = bus(Duration::from_secs(60))?;
    let fwupd = proxy(&conn)?;
    let devices: Vec<Dict> = fwupd
        .call("GetDevices", &())
        .map_err(|err| match err {
            zbus::Error::MethodError(name, _, _)
                if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" =>
            {
                "fwupd isn't running".to_string()
            }
            zbus::Error::MethodError(name, _, _)
                if name.as_str() == "org.freedesktop.fwupd.NothingToDo" =>
            {
                String::new()
            }
            other => format!("fwupd didn't answer: {other}"),
        })
        .or_else(|err| {
            if err.is_empty() {
                Ok(Vec::new())
            } else {
                Err(err)
            }
        })?;
    let devices: Vec<Device> = devices.iter().filter_map(device).collect();
    // no upgrade is an error from GetUpgrades ("No releases found",
    // "current version is ..."), so every error here means none
    let mut list = assemble(devices, |id| {
        let releases: Vec<Dict> = fwupd.call("GetUpgrades", &(id,)).ok()?;
        releases.into_iter().next()
    });
    if !list.devices.is_empty() {
        let remotes: Vec<Dict> = fwupd
            .call("GetRemotes", &())
            .map_err(|err| format!("fwupd didn't list its sources: {err}"))?;
        // the remote kind 1 downloads metadata from the internet
        let remotes: Vec<(bool, bool, Option<u64>)> = remotes
            .iter()
            .map(|remote| {
                let enabled = remote
                    .get("Enabled")
                    .and_then(|value| value.downcast_ref::<bool>().ok())
                    .unwrap_or(false);
                let download = number(remote, "Type") == Some(1);
                (enabled, download, number(remote, "ModificationTime"))
            })
            .collect();
        list.stale = staleness(&remotes, now_secs());
    }
    Ok(list)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// fwupd's progress through the running install, 0 to 100.
pub fn percentage() -> Option<u32> {
    let conn = bus(Duration::from_secs(5)).ok()?;
    let fwupd = proxy(&conn).ok()?;
    let percent: u32 = fwupd.get_property("Percentage").ok()?;
    (1..=100).contains(&percent).then_some(percent)
}

/// How an install ended.
#[derive(Clone, Debug, PartialEq)]
pub enum InstallOutcome {
    Installed,
    /// The password question was dismissed: nothing was changed.
    Cancelled,
    Failed(String),
}

/// pkexec and what it runs as root are named by their full paths:
/// through PATH, a program planted in ~/.local/bin would run as root
/// once the password is typed.
pub(crate) const PKEXEC: &str = "/usr/bin/pkexec";

/// Install the newest release for one device: `fwupdmgr update` for
/// that device alone, with every question answered (`--json` turns the
/// prompts off) and no reboot of its own; the panel offers the restart.
pub fn install(device_id: &str) -> InstallOutcome {
    let child = Command::new(PKEXEC)
        .args([
            "/usr/bin/fwupdmgr",
            "update",
            device_id,
            "--json",
            "--no-reboot-check",
            "--no-unreported-check",
            "--no-metadata-check",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    match child {
        Err(err) => InstallOutcome::Failed(format!("fwupdmgr didn't start: {err}")),
        Ok(out) if out.status.success() => InstallOutcome::Installed,
        Ok(out)
            if crate::updates::pkexec_refused(
                out.status.code(),
                &String::from_utf8_lossy(&out.stdout),
            ) =>
        {
            InstallOutcome::Cancelled
        }
        Ok(out) => InstallOutcome::Failed(failure_words(
            out.status.code(),
            &String::from_utf8_lossy(&out.stdout),
            &String::from_utf8_lossy(&out.stderr),
        )),
    }
}

/// fwupd's own words for a failed install: the JSON error when there is
/// one, else the last line it printed, else the exit code.
fn failure_words(code: Option<i32>, stdout: &str, stderr: &str) -> String {
    if let Ok(doc) = serde_json::from_str::<serde_json::Value>(stdout.trim())
        && let Some(message) = doc
            .pointer("/Error/Message")
            .or_else(|| doc.get("Error"))
            .and_then(|value| value.as_str())
    {
        return message.to_string();
    }
    let last = |text: &str| {
        text.lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_string)
    };
    last(stderr)
        .or_else(|| last(stdout))
        .unwrap_or_else(|| match code {
            Some(code) => format!("fwupdmgr exited {code}"),
            None => "fwupdmgr was stopped".into(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::{Str, Value};

    fn dict(pairs: &[(&str, Value<'static>)]) -> Dict {
        pairs
            .iter()
            .map(|(key, value)| {
                (
                    key.to_string(),
                    OwnedValue::try_from(value.try_clone().unwrap()).unwrap(),
                )
            })
            .collect()
    }

    fn dev(id: &str, name: &str, version: &str, flags: u64, state: u32, plugin: &str) -> Device {
        device(&dict(&[
            ("DeviceId", Value::Str(Str::from(id.to_string()))),
            ("Name", Value::Str(Str::from(name.to_string()))),
            ("Version", Value::Str(Str::from(version.to_string()))),
            ("Flags", Value::U64(flags)),
            ("UpdateState", Value::U32(state)),
            ("Plugin", Value::Str(Str::from(plugin.to_string()))),
        ]))
        .unwrap()
    }

    /// Flags lifted from a live fwupd 2.1.10: the system firmware
    /// (570425611) and the NVMe drive (4503600164372491).
    #[test]
    fn the_list_takes_updatable_devices_and_their_offers() {
        let devices = vec![
            dev(
                "uefi",
                "System Firmware",
                "65560",
                570_425_611,
                0,
                "uefi_capsule",
            ),
            dev(
                "ssd",
                "Samsung SSD 990 PRO 2TB",
                "4B2QJXD7",
                4_503_600_164_372_491,
                0,
                "nvme",
            ),
            dev("cpu", "Ryzen 5", "0x0a40410a", 1, 0, "cpu"),
            dev(
                "cam",
                "Integrated Camera",
                "59.14",
                4_503_599_627_370_498,
                2,
                "dfu",
            ),
        ];
        let list = assemble(devices, |id| match id {
            "ssd" => Some(dict(&[
                ("Version", Value::Str(Str::from("4B2QJXD8"))),
                ("Vendor", Value::Str(Str::from("Samsung"))),
            ])),
            _ => None,
        });
        assert_eq!(
            list.devices,
            vec![
                "System Firmware",
                "Samsung SSD 990 PRO 2TB",
                "Integrated Camera"
            ]
        );
        assert_eq!(list.updates.len(), 1);
        let ssd = &list.updates[0];
        assert_eq!(
            (ssd.current.as_str(), ssd.new.as_str()),
            ("4B2QJXD7", "4B2QJXD8")
        );
        assert_eq!(ssd.vendor.as_deref(), Some("Samsung"));
        assert!(
            ssd.needs_restart,
            "the NVMe drive needs a shutdown to switch"
        );
        assert_eq!(ssd.kind, DeviceKind::Storage);
        assert!(list.pending_restart.is_empty());
    }

    #[test]
    fn an_installed_update_waits_for_the_restart() {
        let devices = vec![dev(
            "dbx",
            "UEFI dbx",
            "497",
            4_653_133_745_619_235,
            STATE_NEEDS_REBOOT,
            "uefi_dbx",
        )];
        let list = assemble(devices, |_| None);
        assert_eq!(list.pending_restart, vec!["UEFI dbx"]);
        assert!(list.updates.is_empty());
    }

    #[test]
    fn old_or_missing_metadata_is_said() {
        let day = 86_400;
        let now = 1_000 * day;
        assert_eq!(staleness(&[(true, true, Some(now - day))], now), None);
        assert_eq!(
            staleness(
                &[(true, true, Some(now - 45 * day)), (false, true, Some(now))],
                now
            )
            .as_deref(),
            Some("fwupd's list of firmware is 45 days old.")
        );
        assert!(
            staleness(&[(true, true, Some(u64::MAX))], now)
                .unwrap()
                .contains("yet")
        );
        assert!(
            staleness(&[(true, false, None)], now)
                .unwrap()
                .contains("No online firmware source")
        );
    }

    #[test]
    fn a_failed_install_keeps_fwupds_words() {
        assert_eq!(
            failure_words(
                Some(1),
                r#"{"Error":{"Domain":"FwupdError","Message":"System requires external power source"}}"#,
                ""
            ),
            "System requires external power source"
        );
        assert_eq!(
            failure_words(Some(1), "", "Decompressing…\nDevice is locked\n"),
            "Device is locked"
        );
        assert_eq!(failure_words(Some(3), "", ""), "fwupdmgr exited 3");
    }
}

//! Removable drives through udisks2 (#192): which drives there are,
//! mounted or not, and formatting one.
//!
//! A background thread reads udisks2's objects every 2 seconds, so the
//! sidebar never waits on D-Bus. Only removable drives are listed, and
//! never one udisks2 marks as a system disk or one with a file system
//! mounted outside the places removable drives mount (`/run/media`,
//! `/media`, `/mnt`): that is how the disk kumaOS runs from stays out.
//! udisks2 asks for the admin password through polkit when it needs one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const UDISKS: &str = "org.freedesktop.UDisks2";
const ROOT: &str = "/org/freedesktop/UDisks2";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const PARTITION: &str = "org.freedesktop.UDisks2.Partition";
const TABLE: &str = "org.freedesktop.UDisks2.PartitionTable";
const FILESYSTEM: &str = "org.freedesktop.UDisks2.Filesystem";
const ENCRYPTED: &str = "org.freedesktop.UDisks2.Encrypted";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";

/// One removable drive, as the sidebar and the format dialog see it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Drive {
    /// the whole disk's block object, which Format works on
    pub object: String,
    /// the drive's own object, which names its maker, model and serial:
    /// another stick in the same port gets the same block object, but
    /// not this
    pub drive: String,
    /// the disk's device, such as `/dev/sdb`
    pub device: String,
    /// the maker and model, such as "SanDisk Ultra"
    pub name: String,
    pub size: u64,
    /// "USB drive" or "Memory card"
    pub kind: &'static str,
    /// the first file system's name and type, if it has one
    pub label: Option<String>,
    pub fs_type: Option<String>,
    /// where its file systems are mounted
    pub mounts: Vec<PathBuf>,
    /// a file system that could be mounted: the sidebar mounts it on
    /// a click
    pub mountable: Option<String>,
    /// file systems to unmount, then encrypted parts to lock, before
    /// a format
    pub teardown: Vec<Teardown>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Teardown {
    Unmount(String),
    Lock(String),
}

impl Drive {
    /// "SanDisk Ultra" or, for a drive without a maker or model, its
    /// kind.
    pub fn title(&self) -> String {
        if self.name.is_empty() {
            self.kind.to_string()
        } else {
            self.name.clone()
        }
    }

    /// What the drive holds now, for the dialog: "now exFAT, named
    /// CAMERA", or that Fedora can't read it.
    pub fn now(&self) -> String {
        match (&self.fs_type, &self.label) {
            (Some(fs), Some(label)) => format!("now {}, named {label}", fs_name(fs)),
            (Some(fs), None) => format!("now {}", fs_name(fs)),
            _ => "Fedora can't read what is on it, or it is blank".to_string(),
        }
    }
}

/// A file system's usual name: "exfat" reads "exFAT".
pub(crate) fn fs_name(fs: &str) -> String {
    match fs {
        "exfat" => "exFAT".into(),
        "vfat" => "FAT32".into(),
        "ntfs" => "NTFS".into(),
        "crypto_LUKS" => "encrypted".into(),
        other => other.to_string(),
    }
}

/// The formats Koguma offers, in the dialog's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    ExFat,
    Fat32,
    Ntfs,
    Ext4,
}

impl Format {
    pub const ALL: [Format; 4] = [Format::ExFat, Format::Fat32, Format::Ntfs, Format::Ext4];

    pub fn label(self) -> &'static str {
        match self {
            Format::ExFat => "exFAT",
            Format::Fat32 => "FAT32",
            Format::Ntfs => "NTFS",
            Format::Ext4 => "ext4",
        }
    }

    pub fn note(self) -> &'static str {
        match self {
            Format::ExFat => "Windows, Mac, cameras and TVs. The usual choice",
            Format::Fat32 => "Older devices. Files up to 4 GB",
            Format::Ntfs => "Windows, and read-only on a Mac",
            Format::Ext4 => "Linux only",
        }
    }

    /// udisks2's name for it.
    fn udisks(self) -> &'static str {
        match self {
            Format::ExFat => "exfat",
            Format::Fat32 => "vfat",
            Format::Ntfs => "ntfs",
            Format::Ext4 => "ext4",
        }
    }

    /// The MBR partition type: what cameras and other systems look at.
    fn partition_type(self, encrypted: bool, table: &str) -> &'static str {
        // GPT's types: Linux file system, and Microsoft basic data
        let linux = self == Format::Ext4 || encrypted;
        match (table, linux) {
            ("gpt", true) => "0fc63daf-8483-4772-8e79-3d69d8477de4",
            ("gpt", false) => "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7",
            (_, true) => "0x83",
            _ => match self {
                Format::ExFat | Format::Ntfs => "0x07",
                _ => "0x0c",
            },
        }
    }

    /// The longest name the file system takes, in its own units: bytes
    /// for FAT32 and ext4, UTF-16 units for exFAT and NTFS.
    pub fn name_limit(self) -> usize {
        match self {
            Format::ExFat => 15,
            Format::Fat32 => 11,
            Format::Ntfs => 32,
            Format::Ext4 => 16,
        }
    }

    /// Whether `name` fits; an empty name always does.
    pub fn name_fits(self, name: &str) -> bool {
        let used = match self {
            Format::ExFat | Format::Ntfs => name.encode_utf16().count(),
            Format::Fat32 | Format::Ext4 => name.len(),
        };
        used <= self.name_limit()
    }
}

/// What the format dialog asks for.
#[derive(Clone, Debug)]
pub(crate) struct FormatRequest {
    pub format: Format,
    pub name: String,
    /// a password encrypts the drive with LUKS
    pub password: Option<String>,
}

type Properties = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Properties>>;

/// The drives the last read found, kept by the background thread.
pub(crate) fn drives() -> Vec<Drive> {
    watched()
        .lock()
        .map(|drives| drives.clone())
        .unwrap_or_default()
}

fn watched() -> &'static Arc<Mutex<Vec<Drive>>> {
    static DRIVES: OnceLock<Arc<Mutex<Vec<Drive>>>> = OnceLock::new();
    DRIVES.get_or_init(|| {
        let drives = Arc::new(Mutex::new(Vec::new()));
        let shared = drives.clone();
        let spawned = std::thread::Builder::new()
            .name("udisks".into())
            .spawn(move || watch(shared));
        if let Err(err) = spawned {
            log::error!("udisks: no watcher thread: {err}");
        }
        drives
    })
}

/// Read again now, such as after a format, rather than in 2 seconds.
pub(crate) fn refresh_now() {
    if let Ok(found) = read_drives()
        && let Ok(mut drives) = watched().lock()
    {
        *drives = found;
    }
}

fn watch(drives: Arc<Mutex<Vec<Drive>>>) {
    // one line per outage, not one per read
    let mut reported = false;
    loop {
        match read_drives() {
            Ok(found) => {
                reported = false;
                if let Ok(mut drives) = drives.lock() {
                    *drives = found;
                }
            }
            Err(err) => {
                if !reported {
                    log::info!("udisks: no drives read: {err:#}");
                    reported = true;
                }
                if let Ok(mut drives) = drives.lock() {
                    drives.clear();
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn connection() -> zbus::Result<zbus::blocking::Connection> {
    static CONNECTION: OnceLock<zbus::blocking::Connection> = OnceLock::new();
    if let Some(conn) = CONNECTION.get() {
        return Ok(conn.clone());
    }
    let conn = zbus::blocking::Connection::system()?;
    Ok(CONNECTION.get_or_init(|| conn).clone())
}

fn proxy<'a>(object: &'a str, interface: &'a str) -> zbus::Result<zbus::blocking::Proxy<'a>> {
    zbus::blocking::Proxy::new(&connection()?, UDISKS, object, interface)
}

fn read_drives() -> anyhow::Result<Vec<Drive>> {
    let manager = proxy(ROOT, "org.freedesktop.DBus.ObjectManager")?;
    let objects: Objects = manager.call("GetManagedObjects", &())?;
    Ok(find_drives(&objects))
}

fn string(props: &Properties, key: &str) -> Option<String> {
    match props.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => Some(s.to_string()),
        Some(Value::ObjectPath(p)) => Some(p.to_string()),
        _ => None,
    }
}

fn boolean(props: &Properties, key: &str) -> bool {
    matches!(props.get(key).map(|v| &**v), Some(Value::Bool(true)))
}

fn number(props: &Properties, key: &str) -> u64 {
    match props.get(key).map(|v| &**v) {
        Some(Value::U64(n)) => *n,
        _ => 0,
    }
}

/// An `ay` holding a path, with or without its closing nul.
fn bytes_path(value: &Value) -> Option<PathBuf> {
    let Value::Array(array) = value else {
        return None;
    };
    let mut bytes: Vec<u8> = array
        .iter()
        .filter_map(|b| match b {
            Value::U8(b) => Some(*b),
            _ => None,
        })
        .collect();
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    use std::os::unix::ffi::OsStringExt;
    (!bytes.is_empty()).then(|| PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

fn mount_points(props: &Properties) -> Vec<PathBuf> {
    match props.get("MountPoints").map(|v| &**v) {
        Some(Value::Array(array)) => array.iter().filter_map(bytes_path).collect(),
        _ => Vec::new(),
    }
}

/// Where a removable drive's file system may be mounted. Anywhere else
/// means the system uses it.
fn removable_mount(path: &Path) -> bool {
    ["/run/media/", "/media/", "/mnt/"]
        .iter()
        .any(|root| path.starts_with(root))
}

/// The removable drives in udisks2's objects, by device name.
fn find_drives(objects: &Objects) -> Vec<Drive> {
    let get = |path: &str, iface: &str| -> Option<&Properties> {
        objects
            .iter()
            .find(|(p, _)| p.as_str() == path)
            .and_then(|(_, ifaces)| ifaces.get(iface))
    };
    let mut drives = Vec::new();
    for (path, ifaces) in objects {
        let (Some(block), None) = (ifaces.get(BLOCK), ifaces.get(PARTITION)) else {
            continue;
        };
        let Some(drive_path) = string(block, "Drive").filter(|d| d != "/") else {
            continue;
        };
        let Some(drive) = get(&drive_path, DRIVE) else {
            continue;
        };
        let bus = string(drive, "ConnectionBus").unwrap_or_default();
        let removable = boolean(drive, "Removable")
            || boolean(drive, "MediaRemovable")
            || bus == "usb"
            || bus == "sdio";
        let size = number(block, "Size");
        if !removable || size == 0 || boolean(block, "HintSystem") || boolean(block, "HintIgnore") {
            continue;
        }
        // the disk, its partitions, and what they unlock to
        let mut parts: Vec<(&str, &HashMap<String, Properties>)> = vec![(path.as_str(), ifaces)];
        for (p, i) in objects {
            if let Some(part) = i.get(PARTITION)
                && string(part, "Table").as_deref() == Some(path.as_str())
            {
                parts.push((p.as_str(), i));
            }
        }
        let backing: Vec<String> = parts.iter().map(|(p, _)| p.to_string()).collect();
        for (p, i) in objects {
            if let Some(b) = i.get(BLOCK)
                && string(b, "CryptoBackingDevice").is_some_and(|c| backing.contains(&c))
            {
                parts.push((p.as_str(), i));
            }
        }
        parts.sort_by_key(|(p, _)| p.to_string());

        let mut mounts = Vec::new();
        let mut mountable = None;
        let mut teardown_unmount = Vec::new();
        let mut teardown_lock = Vec::new();
        let mut label = None;
        let mut fs_type = None;
        for (p, i) in &parts {
            if let Some(fs) = i.get(FILESYSTEM) {
                let points = mount_points(fs);
                if points.is_empty() {
                    mountable.get_or_insert_with(|| p.to_string());
                } else {
                    teardown_unmount.push(Teardown::Unmount(p.to_string()));
                }
                mounts.extend(points);
            }
            if let Some(enc) = i.get(ENCRYPTED)
                && string(enc, "CleartextDevice").is_some_and(|c| c != "/")
            {
                teardown_lock.push(Teardown::Lock(p.to_string()));
            }
            if let Some(b) = i.get(BLOCK)
                && fs_type.is_none()
                && matches!(
                    string(b, "IdUsage").as_deref(),
                    Some("filesystem" | "crypto")
                )
            {
                fs_type = string(b, "IdType").filter(|t| !t.is_empty());
                label = string(b, "IdLabel").filter(|l| !l.is_empty());
            }
        }
        // a file system the system mounted is the system's disk
        if mounts.iter().any(|m| !removable_mount(m)) {
            continue;
        }
        let device = block
            .get("Device")
            .and_then(|v| bytes_path(v))
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let name = [string(drive, "Vendor"), string(drive, "Model")]
            .into_iter()
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let card = bus == "sdio" || device.starts_with("/dev/mmcblk");
        teardown_unmount.extend(teardown_lock);
        drives.push(Drive {
            object: path.to_string(),
            drive: drive_path.clone(),
            device,
            name,
            size,
            kind: if card { "Memory card" } else { "USB drive" },
            label,
            fs_type,
            mounts,
            mountable,
            teardown: teardown_unmount,
        });
    }
    drives.sort_by(|a, b| a.device.cmp(&b.device));
    drives
}

/// Whether two reads are the same drive: the same disk, in the same
/// port, of the same size.
pub(crate) fn same_drive(a: &Drive, b: &Drive) -> bool {
    a.object == b.object && a.drive == b.drive && a.size == b.size
}

/// udisks2's own words for a failed call.
fn said(err: zbus::Error) -> anyhow::Error {
    match err {
        zbus::Error::MethodError(_, Some(text), _) => anyhow::anyhow!(text),
        other => anyhow::anyhow!(other),
    }
}

fn no_options() -> HashMap<&'static str, Value<'static>> {
    HashMap::new()
}

/// Mount a file system and say where.
pub(crate) fn mount(object: &str) -> anyhow::Result<PathBuf> {
    let fs = proxy(object, FILESYSTEM)?;
    let path: String = fs.call("Mount", &(no_options(),)).map_err(said)?;
    refresh_now();
    Ok(PathBuf::from(path))
}

/// The partition table a drive gets: MBR, which every computer and
/// camera reads, unless the drive is past the 2 TiB MBR can address.
fn partition_table(size: u64) -> &'static str {
    if size > 2 << 40 { "gpt" } else { "dos" }
}

/// Erase the drive and give it one partition in the chosen format,
/// then mount it and say where. Blocks until udisks2 is done.
pub(crate) fn format(chosen: &Drive, request: &FormatRequest) -> anyhow::Result<PathBuf> {
    // the drive as it is now: the one chosen may have been pulled out,
    // and another plugged in gets the same block object
    let drive = read_drives()?
        .into_iter()
        .find(|now| same_drive(now, chosen))
        .ok_or_else(|| {
            anyhow::anyhow!("The drive changed since you chose it, so nothing was erased")
        })?;
    for step in &drive.teardown {
        match step {
            Teardown::Unmount(object) => {
                proxy(object, FILESYSTEM)?
                    .call::<_, _, ()>("Unmount", &(no_options(),))
                    .map_err(said)?;
            }
            Teardown::Lock(object) => {
                proxy(object, ENCRYPTED)?
                    .call::<_, _, ()>("Lock", &(no_options(),))
                    .map_err(said)?;
            }
        }
    }
    let table = partition_table(drive.size);
    let mut table_options = no_options();
    table_options.insert("tear-down", Value::from(true));
    proxy(&drive.object, BLOCK)?
        .call::<_, _, ()>("Format", &(table, table_options))
        .map_err(said)?;

    let mut fs_options = no_options();
    if !request.name.is_empty() {
        fs_options.insert("label", Value::from(request.name.clone()));
    }
    if request.format == Format::Ext4 {
        // the top folder is yours, not root's
        fs_options.insert("take-ownership", Value::from(true));
    }
    if let Some(password) = &request.password {
        fs_options.insert("encrypt.passphrase", Value::from(password.clone()));
        fs_options.insert("encrypt.type", Value::from("luks2"));
    }
    let encrypted = request.password.is_some();
    let partition: OwnedObjectPath = proxy(&drive.object, TABLE)?
        .call(
            "CreatePartitionAndFormat",
            &(
                0u64,
                0u64,
                request.format.partition_type(encrypted, table),
                "",
                no_options(),
                request.format.udisks(),
                fs_options,
            ),
        )
        .map_err(said)?;

    let filesystem = match &request.password {
        Some(password) => {
            let cleartext: OwnedObjectPath = proxy(partition.as_str(), ENCRYPTED)?
                .call("Unlock", &(password.as_str(), no_options()))
                .map_err(said)?;
            cleartext.to_string()
        }
        None => partition.to_string(),
    };
    mount(&filesystem)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(pairs: Vec<(&str, Value<'static>)>) -> Properties {
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), OwnedValue::try_from(v).unwrap()))
            .collect()
    }

    fn path_bytes(p: &str) -> Value<'static> {
        let mut bytes = p.as_bytes().to_vec();
        bytes.push(0);
        Value::from(bytes)
    }

    fn object(objects: &mut Objects, path: &str, ifaces: Vec<(&str, Properties)>) {
        objects.insert(
            OwnedObjectPath::try_from(path.to_string()).unwrap(),
            ifaces
                .into_iter()
                .map(|(i, p)| (i.to_string(), p))
                .collect(),
        );
    }

    fn drive(objects: &mut Objects, name: &str, bus: &str, removable: bool) {
        object(
            objects,
            &format!("/org/freedesktop/UDisks2/drives/{name}"),
            vec![(
                DRIVE,
                props(vec![
                    ("Vendor", Value::from("SanDisk")),
                    ("Model", Value::from("Ultra ")),
                    ("ConnectionBus", Value::from(bus.to_string())),
                    ("Removable", Value::from(removable)),
                ]),
            )],
        );
    }

    fn disk(objects: &mut Objects, dev: &str, drive: &str, system: bool) {
        object(
            objects,
            &format!("/org/freedesktop/UDisks2/block_devices/{dev}"),
            vec![(
                BLOCK,
                props(vec![
                    ("Device", path_bytes(&format!("/dev/{dev}"))),
                    (
                        "Drive",
                        Value::from(
                            zbus::zvariant::ObjectPath::try_from(format!(
                                "/org/freedesktop/UDisks2/drives/{drive}"
                            ))
                            .unwrap(),
                        ),
                    ),
                    ("Size", Value::from(32_000_000_000u64)),
                    ("HintSystem", Value::from(system)),
                ]),
            )],
        );
    }

    fn partition(objects: &mut Objects, dev: &str, disk: &str, label: &str, mounted: Option<&str>) {
        let points: Vec<Value<'static>> = mounted.into_iter().map(path_bytes).collect();
        let mut array =
            zbus::zvariant::Array::new(&zbus::zvariant::Signature::try_from("ay").unwrap());
        for point in points {
            array.append(point).unwrap();
        }
        object(
            objects,
            &format!("/org/freedesktop/UDisks2/block_devices/{dev}"),
            vec![
                (
                    BLOCK,
                    props(vec![
                        ("Device", path_bytes(&format!("/dev/{dev}"))),
                        ("IdUsage", Value::from("filesystem")),
                        ("IdType", Value::from("exfat")),
                        ("IdLabel", Value::from(label.to_string())),
                        ("Size", Value::from(31_000_000_000u64)),
                    ]),
                ),
                (
                    PARTITION,
                    props(vec![(
                        "Table",
                        Value::from(
                            zbus::zvariant::ObjectPath::try_from(format!(
                                "/org/freedesktop/UDisks2/block_devices/{disk}"
                            ))
                            .unwrap(),
                        ),
                    )]),
                ),
                (FILESYSTEM, props(vec![("MountPoints", Value::from(array))])),
            ],
        );
    }

    #[test]
    fn only_removable_drives_are_listed_and_never_the_system_disk() {
        let mut objects = Objects::new();
        // a USB stick, mounted where removable drives mount
        drive(&mut objects, "stick", "usb", true);
        disk(&mut objects, "sdb", "stick", false);
        partition(
            &mut objects,
            "sdb1",
            "sdb",
            "CAMERA",
            Some("/run/media/me/CAMERA"),
        );
        // a blank card in a reader: no partitions at all
        drive(&mut objects, "card", "sdio", true);
        disk(&mut objects, "mmcblk0", "card", false);
        // the internal disk
        drive(&mut objects, "nvme", "", false);
        disk(&mut objects, "nvme0n1", "nvme", true);
        partition(
            &mut objects,
            "nvme0n1p3",
            "nvme0n1",
            "fedora",
            Some("/sysroot"),
        );
        // a USB disk kumaOS runs from: removable, but mounted as root
        drive(&mut objects, "usbroot", "usb", true);
        disk(&mut objects, "sdc", "usbroot", false);
        partition(&mut objects, "sdc3", "sdc", "fedora", Some("/sysroot"));

        let drives = find_drives(&objects);
        let devices: Vec<&str> = drives.iter().map(|d| d.device.as_str()).collect();
        assert_eq!(devices, ["/dev/mmcblk0", "/dev/sdb"]);

        let card = &drives[0];
        assert_eq!(card.kind, "Memory card");
        assert_eq!(card.fs_type, None);
        assert!(card.mounts.is_empty() && card.mountable.is_none());
        assert_eq!(
            card.now(),
            "Fedora can't read what is on it, or it is blank"
        );

        let stick = &drives[1];
        assert_eq!(stick.title(), "SanDisk Ultra");
        assert_eq!(stick.kind, "USB drive");
        assert_eq!(stick.mounts, [PathBuf::from("/run/media/me/CAMERA")]);
        assert_eq!(stick.now(), "now exFAT, named CAMERA");
        assert_eq!(
            stick.teardown,
            [Teardown::Unmount(
                "/org/freedesktop/UDisks2/block_devices/sdb1".into()
            )]
        );
    }

    #[test]
    fn an_unmounted_file_system_can_be_mounted_from_the_sidebar() {
        let mut objects = Objects::new();
        drive(&mut objects, "stick", "usb", true);
        disk(&mut objects, "sdb", "stick", false);
        partition(&mut objects, "sdb1", "sdb", "PHOTOS", None);
        let drives = find_drives(&objects);
        assert_eq!(
            drives[0].mountable.as_deref(),
            Some("/org/freedesktop/UDisks2/block_devices/sdb1")
        );
        assert!(drives[0].teardown.is_empty());
    }

    #[test]
    fn each_format_keeps_names_to_its_own_limit() {
        assert!(Format::Fat32.name_fits("CAMERA"));
        assert!(!Format::Fat32.name_fits("HOLIDAY 2026"));
        assert!(Format::ExFat.name_fits("HOLIDAY 2026"));
        // exFAT counts characters, ext4 counts bytes
        assert!(Format::ExFat.name_fits("写真フォルダ"));
        assert!(!Format::Ext4.name_fits("写真フォルダ"));
        assert!(Format::Ext4.name_fits(""));
        assert_eq!(Format::Fat32.partition_type(false, "dos"), "0x0c");
        assert_eq!(
            Format::Ext4.partition_type(false, "gpt"),
            "0fc63daf-8483-4772-8e79-3d69d8477de4"
        );
        assert_eq!(partition_table(3 << 40), "gpt");
        assert_eq!(partition_table(64 << 30), "dos");
        assert_eq!(Format::ExFat.partition_type(true, "dos"), "0x83");
    }
}

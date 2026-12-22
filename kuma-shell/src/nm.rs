//! The NetworkManager watcher: NM's own D-Bus signals stand in for
//! the nmcli spawns behind the shell's network state (online, wifi,
//! ssid, radio). The manager and every device emit property changes;
//! the watcher listens once on the service-wide signal stream,
//! recomputes the state from properties on each event, and lands it
//! on the entity. A state that changes a few times a day stopped
//! paying three nmcli spawns every two seconds.
//!
//! The nmcli poll stays as the fallback seam: `watch_live` gates the
//! sysmon pass's idle state reads off while the bus is healthy, and
//! when the watcher dies the flag clears and the poll takes the
//! state back. The Wi-Fi panel's AP scan keeps its nmcli paths (the
//! watcher never touches the scan-owned lists, it preserves them).

use std::sync::atomic::{AtomicBool, Ordering};

use futures_lite::StreamExt;
use zbus::zvariant::OwnedObjectPath;

use crate::sysmon::{NetworkState, SysMon};

/// NetworkManager's bus coordinates: the manager object speaks its
/// own interface on its own path, and every signal the service emits
/// arrives on the manager proxy's stream.
const NM: &str = "org.freedesktop.NetworkManager";
const PATH: &str = "/org/freedesktop/NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";

/// Only an activated device carries a connection.
const STATE_ACTIVATED: u32 = 100;
/// The device types the bar's internet widget understands: the
/// first activated wifi or ethernet device speaks for the machine,
/// exactly as nmcli's device status did.
const TYPE_ETHERNET: u32 = 1;
const TYPE_WIFI: u32 = 2;
/// NM's connectivity: NONE is the only offline answer. Unknown and
/// the portal states count as online, matching the old nmcli read
/// where anything but "none" was online.
const CONNECTIVITY_NONE: u32 = 2;
/// How long the watcher swallows a signal burst before one state
/// read. A connect or disconnect emits one property change per device
/// and per active connection; 100ms covers a burst without a human
/// noticing the latency.
const NM_QUIET_WINDOW: std::time::Duration = std::time::Duration::from_millis(100);

/// Set once the watcher has landed its first read. The sysmon
/// network pass stands its idle state reads down while it holds.
/// Cleared when the watcher dies: the poll takes the state back.
static WATCH_LIVE: AtomicBool = AtomicBool::new(false);

/// Whether the D-Bus watcher owns the network state right now.
pub fn watch_live() -> bool {
    WATCH_LIVE.load(Ordering::Relaxed)
}

/// Start the watcher. It dies quiet: the error is logged, the flag
/// clears, and the nmcli poll takes the state back.
pub fn spawn(state: gpui::WeakEntity<SysMon>, cx: &mut gpui::App) {
    cx.spawn(async move |cx| {
        if let Err(err) = run(state, cx).await {
            log::error!("nm watcher: {err:#}");
        }
        WATCH_LIVE.store(false, Ordering::Relaxed);
    })
    .detach();
}

async fn run(state: gpui::WeakEntity<SysMon>, cx: &mut gpui::AsyncApp) -> anyhow::Result<()> {
    let connection = zbus::connection::Builder::system()?.build().await?;
    let manager = proxy(&connection, PATH, NM).await?;
    // subscribe before the first read: anything that changes under
    // the initial land queues on the stream and re-syncs on tick one
    let mut signals = manager.receive_all_signals().await?;

    land(&state, cx, read_state(&connection).await?).await;
    WATCH_LIVE.store(true, Ordering::Relaxed);

    while let Some(msg) = signals.next().await {
        // the service-wide stream carries every signal NM emits;
        // property changes are the ones that move the state
        let header = msg.header();
        if header.member().map(|m| m.as_str()) != Some("PropertiesChanged") {
            continue;
        }
        // a connect or disconnect emits one change per device and per
        // active connection; a full device walk per packet is
        // unbounded work. Swallow the rest of the burst for a quiet
        // window, then read once: the read lands fresher than every
        // change it covers, and the next burst re-syncs anyway.
        let drain = async {
            while let Some(msg) = signals.next().await {
                let _ = msg.header().member();
            }
        };
        smol::future::or(drain, async {
            smol::Timer::after(NM_QUIET_WINDOW).await;
        })
        .await;
        match read_state(&connection).await {
            Ok(network) => land(&state, cx, network).await,
            // a missed read (NM restarting under us) is not fatal:
            // the next signal re-syncs the state
            Err(err) => log::error!("nm recompute: {err:#}"),
        }
    }
    anyhow::bail!("signal stream ended");
}

/// An untyped proxy with caching off: the watcher reads on demand,
/// on the event, and a cached property could serve the stale value
/// the signal that woke us was about to replace.
async fn proxy(
    connection: &zbus::Connection,
    path: &str,
    interface: &str,
) -> zbus::Result<zbus::Proxy<'static>> {
    zbus::proxy::Builder::<zbus::Proxy>::new(connection)
        .destination(NM.to_string())?
        .path(path.to_string())?
        .interface(interface.to_string())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

/// The whole network state, read from properties: two manager gets,
/// two gets per device, one per active connection. No fork, no
/// exec, no thread.
async fn read_state(connection: &zbus::Connection) -> zbus::Result<NetworkState> {
    let manager = proxy(connection, PATH, NM).await?;
    let online = manager.get_property::<u32>("Connectivity").await? != CONNECTIVITY_NONE;
    let wifi_enabled: bool = manager.get_property("WirelessEnabled").await?;
    let devices: Vec<OwnedObjectPath> = manager.get_property("Devices").await?;

    let mut network = NetworkState {
        online,
        wifi: false,
        ssid: None,
        wifi_enabled,
        access_points: Vec::new(),
        saved: Vec::new(),
        vpn: None,
        vpn_defined: Vec::new(),
    };
    let mut probed = Vec::with_capacity(devices.len());
    for path in &devices {
        let device = proxy(connection, path.as_str(), DEVICE).await?;
        // a device can leave between the list and the read; it
        // simply does not count this round
        let state: u32 = match device.get_property("State").await {
            Ok(state) => state,
            Err(_) => continue,
        };
        let kind: u32 = device.get_property("DeviceType").await.unwrap_or(0);
        probed.push((kind, state));
    }
    if let Some(kind) = pick_device(&probed) {
        network.wifi = kind == TYPE_WIFI;
        network.ssid = find_connection_id(connection, &devices, kind).await;
    }
    // the active tunnel: an ActiveConnection whose Vpn flag (or
    // wireguard type) says so. The manager's list, not the devices':
    // a VPN's backing device's type varies by plugin
    if let Ok(active_conns) = manager
        .get_property::<Vec<OwnedObjectPath>>("ActiveConnections")
        .await
    {
        for path in active_conns {
            let Some(active) = proxy(connection, path.as_str(), ACTIVE).await.ok() else {
                continue;
            };
            let vpn_flag: bool = active.get_property("Vpn").await.unwrap_or(false);
            let ctype: String = active.get_property("Type").await.unwrap_or_default();
            if !vpn_flag && ctype != "vpn" && ctype != "wireguard" {
                continue;
            }
            if let Ok(id) = active.get_property::<String>("Id").await {
                network.vpn = Some(id);
                break;
            }
        }
    }
    Ok(network)
}

/// The speaker of the machine, in NM's own order: the first
/// activated wifi or ethernet device. Pure so the order rule has a
/// test.
fn pick_device(probed: &[(u32, u32)]) -> Option<u32> {
    probed
        .iter()
        .find(|(kind, state)| {
            *state == STATE_ACTIVATED && (*kind == TYPE_ETHERNET || *kind == TYPE_WIFI)
        })
        .map(|(kind, _)| *kind)
}

/// The active connection's name for the first activated device of
/// `kind`: the field nmcli's device status showed as CONNECTION
/// (for wireless, the network's name).
async fn find_connection_id(
    connection: &zbus::Connection,
    devices: &[OwnedObjectPath],
    kind: u32,
) -> Option<String> {
    for path in devices {
        let device = match proxy(connection, path.as_str(), DEVICE).await {
            Ok(device) => device,
            Err(_) => continue,
        };
        if device.get_property::<u32>("DeviceType").await.unwrap_or(0) != kind {
            continue;
        }
        if device.get_property::<u32>("State").await.unwrap_or(0) != STATE_ACTIVATED {
            continue;
        }
        let Ok(active) = device
            .get_property::<OwnedObjectPath>("ActiveConnection")
            .await
        else {
            continue;
        };
        if active.as_str() == "/" {
            continue;
        }
        let Ok(active) = proxy(connection, active.as_str(), ACTIVE).await else {
            continue;
        };
        if let Ok(id) = active.get_property::<String>("Id").await {
            return Some(id);
        }
    }
    None
}

/// Land a fresh read. The AP list and the saved names are
/// scan-owned (the panel's nmcli scans mint them): a state landing
/// preserves both, and a radio flip drops the stale points, whose
/// radio can no longer see them.
async fn land(
    state: &gpui::WeakEntity<SysMon>,
    cx: &mut gpui::AsyncApp,
    mut network: NetworkState,
) {
    let _ = state.update(cx, |sysmon, cx| {
        if let Some(current) = &sysmon.network {
            network.saved = current.saved.clone();
            // the defined-VPN list is the poll's read: the watcher has
            // no cheap road to it, so a landing preserves the last one
            network.vpn_defined = current.vpn_defined.clone();
            if network.wifi_enabled {
                network.access_points = current.access_points.clone();
            }
        }
        if sysmon.network.as_ref() != Some(&network) {
            sysmon.network = Some(network);
            cx.notify();
        }
    });
}

const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
const SETTINGS_CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";

/// The device states a join walks through. Anything from PREPARE up
/// to ACTIVATED is our activation under way; FAILED ends it.
const STATE_DISCONNECTED: u32 = 30;
const STATE_PREPARE: u32 = 40;
const STATE_FAILED: u32 = 120;

/// The AP security flags (NM80211ApSecurityFlags) that pick the
/// key management, and the AP flag that marks WEP.
const SEC_KEY_MGMT_PSK: u32 = 0x100;
const SEC_KEY_MGMT_802_1X: u32 = 0x200;
const SEC_KEY_MGMT_SAE: u32 = 0x400;
const AP_FLAG_PRIVACY: u32 = 0x1;

/// How long a join may take, association and DHCP included: the
/// bound the nmcli join had.
const JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Join a secured network NM has no profile for, with its password.
/// The PSK travels in the D-Bus request, never argv or a file. This
/// replaces `nmcli dev wifi connect ... passwd-file`, which nmcli
/// refuses (#241). A join that fails deletes the profile it made, so
/// a wrong password is not saved and retried on every click.
pub async fn join_with_password(ssid: &str, password: &str) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use std::collections::HashMap;
    use zbus::zvariant::Value;

    let connection = zbus::connection::Builder::system()?.build().await?;
    let manager = proxy(&connection, PATH, NM).await?;
    let devices: Vec<OwnedObjectPath> = manager.get_property("Devices").await?;

    // the strongest access point for this name, on any wifi device
    let mut best: Option<(u8, OwnedObjectPath, OwnedObjectPath, ApSecurity)> = None;
    for device_path in &devices {
        let device = proxy(&connection, device_path.as_str(), DEVICE).await?;
        if device.get_property::<u32>("DeviceType").await.unwrap_or(0) != TYPE_WIFI {
            continue;
        }
        let wireless = proxy(&connection, device_path.as_str(), WIRELESS).await?;
        let points: Vec<OwnedObjectPath> = wireless.call("GetAllAccessPoints", &()).await?;
        for ap_path in points {
            let Ok(ap) = proxy(&connection, ap_path.as_str(), ACCESS_POINT).await else {
                continue;
            };
            let Ok(name) = ap.get_property::<Vec<u8>>("Ssid").await else {
                continue;
            };
            if name != ssid.as_bytes() {
                continue;
            }
            let strength: u8 = ap.get_property("Strength").await.unwrap_or(0);
            if best.as_ref().is_some_and(|(seen, ..)| *seen >= strength) {
                continue;
            }
            let security = ApSecurity {
                flags: ap.get_property("Flags").await.unwrap_or(0),
                wpa: ap.get_property("WpaFlags").await.unwrap_or(0),
                rsn: ap.get_property("RsnFlags").await.unwrap_or(0),
            };
            best = Some((strength, device_path.clone(), ap_path, security));
        }
    }
    let (_, device_path, ap_path, security) =
        best.ok_or_else(|| anyhow::anyhow!("{ssid} is out of range"))?;
    let key_mgmt = key_mgmt(security)?;

    let mut wireless_security = HashMap::new();
    wireless_security.insert("key-mgmt", Value::from(key_mgmt));
    wireless_security.insert("psk", Value::from(password));
    let mut settings: HashMap<&str, HashMap<&str, Value>> = HashMap::new();
    settings.insert("802-11-wireless-security", wireless_security);

    // listen before asking: a quick failure must not slip past
    let device = proxy(&connection, device_path.as_str(), DEVICE).await?;
    let mut changes = device.receive_signal("StateChanged").await?;
    let (profile, _active): (OwnedObjectPath, OwnedObjectPath) = manager
        .call(
            "AddAndActivateConnection",
            &(settings, &device_path, &ap_path),
        )
        .await
        .context("NetworkManager refused the join")?;

    let watch = async {
        // switching networks first takes the old one down: only a
        // state from PREPARE on belongs to this join
        let mut started = false;
        while let Some(msg) = changes.next().await {
            let Ok((new, _old, reason)) = msg.body().deserialize::<(u32, u32, u32)>() else {
                continue;
            };
            match new {
                STATE_ACTIVATED => return Ok(()),
                STATE_FAILED => return Err(join_failure(reason)),
                STATE_DISCONNECTED if started => return Err(join_failure(reason)),
                state if state >= STATE_PREPARE => started = true,
                _ => {}
            }
        }
        Err("NetworkManager stopped answering".to_string())
    };
    let timeout = async {
        smol::Timer::after(JOIN_TIMEOUT).await;
        Err(format!("{ssid} did not answer in time"))
    };
    let outcome = smol::future::or(watch, timeout).await;
    if let Err(message) = outcome {
        if let Ok(profile) = proxy(&connection, profile.as_str(), SETTINGS_CONNECTION).await {
            let _: zbus::Result<()> = profile.call("Delete", &()).await;
        }
        anyhow::bail!(message);
    }
    Ok(())
}

/// An access point's security flags, as NM reports them.
#[derive(Clone, Copy, Debug)]
struct ApSecurity {
    flags: u32,
    wpa: u32,
    rsn: u32,
}

/// The key management a password join uses, chosen as nmcli does: a
/// PSK network (WPA2, or WPA3 in transition mode) is wpa-psk, a pure
/// WPA3 one is sae. Enterprise and WEP networks have no password
/// field to fill in, so they say so instead of failing later.
fn key_mgmt(security: ApSecurity) -> anyhow::Result<&'static str> {
    let any = security.wpa | security.rsn;
    if any & SEC_KEY_MGMT_PSK != 0 {
        Ok("wpa-psk")
    } else if security.rsn & SEC_KEY_MGMT_SAE != 0 {
        Ok("sae")
    } else if any & SEC_KEY_MGMT_802_1X != 0 {
        anyhow::bail!("this network needs a username, which the panel cannot ask for yet")
    } else if security.flags & AP_FLAG_PRIVACY != 0 {
        anyhow::bail!("this network uses WEP, which is not supported")
    } else {
        // an open network takes no password; NM's own default
        Ok("wpa-psk")
    }
}

/// Why a join failed, in plain words, from NM's device state reason
/// (NMDeviceStateReason).
fn join_failure(reason: u32) -> String {
    match reason {
        // no secrets (a bad PSK ends in a secrets request nobody
        // answers), a supplicant disconnect in the handshake
        7 | 8 => "Wrong password. Check it and try again.".to_string(),
        11 => "The network did not answer".to_string(),
        5 | 15..=17 => "Joined, but the network gave no address".to_string(),
        53 => "The network is out of range".to_string(),
        9 | 10 => "Wi-Fi could not start the join".to_string(),
        other => format!("Could not join (NetworkManager reason {other})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn security(flags: u32, wpa: u32, rsn: u32) -> ApSecurity {
        ApSecurity { flags, wpa, rsn }
    }

    #[test]
    fn the_key_management_follows_the_access_point() {
        // WPA2 personal, and WPA3 transition mode (PSK and SAE)
        assert_eq!(key_mgmt(security(1, 0, 0x188)).unwrap(), "wpa-psk");
        assert_eq!(key_mgmt(security(1, 0, 0x588)).unwrap(), "wpa-psk");
        assert_eq!(key_mgmt(security(1, 0x108, 0)).unwrap(), "wpa-psk");
        // WPA3 only
        assert_eq!(key_mgmt(security(1, 0, 0x488)).unwrap(), "sae");
        // enterprise and WEP say why instead
        assert!(key_mgmt(security(1, 0, 0x288)).is_err());
        assert!(key_mgmt(security(1, 0, 0)).is_err());
    }

    #[test]
    fn a_bad_password_reads_as_one() {
        assert_eq!(join_failure(7), "Wrong password. Check it and try again.");
        assert_eq!(join_failure(8), join_failure(7));
        assert_eq!(join_failure(53), "The network is out of range");
        assert!(join_failure(999).contains("999"));
    }

    #[test]
    fn only_none_is_offline() {
        // the old nmcli read: anything but "none" was online, even
        // the unknown answer of a network without connectivity
        // checking
        assert!(!pick_online(CONNECTIVITY_NONE));
        assert!(pick_online(1)); // unknown
        assert!(pick_online(3)); // portal
        assert!(pick_online(4)); // limited
        assert!(pick_online(5)); // full
    }

    fn pick_online(connectivity: u32) -> bool {
        connectivity != CONNECTIVITY_NONE
    }

    #[test]
    fn the_first_activated_wifi_or_ethernet_device_speaks() {
        // NM's own order decides: loopback (19) never counts, an
        // ethernet device ahead of a wifi one wins
        assert_eq!(
            pick_device(&[(19, 100), (2, 100), (1, 100)]),
            Some(TYPE_WIFI)
        );
        assert_eq!(pick_device(&[(19, 100), (1, 100)]), Some(TYPE_ETHERNET));
        // connecting devices (state 30 and below) do not
        assert_eq!(pick_device(&[(2, 30), (1, 10)]), None);
        assert_eq!(pick_device(&[]), None);
    }
}

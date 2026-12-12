//! The BlueZ watcher: the adapter, its devices, and their batteries
//! over D-Bus. Any signal from BlueZ is a reason to look, and one
//! GetManagedObjects call answers with the whole state, so there is no
//! per-device read and nothing to patch together. The acts (connect,
//! pair, discovery, power) stay on `bluetoothctl` and ask for a
//! refresh as they finish.
//!
//! Signals and calls ride separate connections. zbus stops reading a
//! connection while one of its signal queues is full, and a discovery
//! scan signals for every advertisement it hears: on one connection, a
//! burst during a read would block the reply that read is waiting for.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures_lite::{StreamExt, stream};
use smol::channel::Receiver;
use zbus::message::Type;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::{Connection, MatchRule, MessageStream};

use crate::sysmon::{BluetoothDevice, BluetoothState, SysMon};

const BLUEZ: &str = "org.bluez";
const DBUS: &str = "org.freedesktop.DBus";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";

/// How long a burst settles before its one read: a connect is a run of
/// property changes, and discovery never stops sending them.
const QUIET_WINDOW: Duration = Duration::from_millis(250);
/// A read past this is a wedged daemon.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const RECONNECT_AFTER: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// A watch that lasted this long was healthy: its end starts the
/// backoff over.
const RECONNECT_RESET: Duration = Duration::from_secs(60);

type Properties = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Properties>>;

/// Keep the watch up for the life of the shell. `refresh` asks for a
/// read now; it closes with the entity, and that ends the watch.
pub fn spawn(state: gpui::WeakEntity<SysMon>, refresh: Receiver<()>, cx: &mut gpui::App) {
    cx.spawn(async move |cx| {
        let mut backoff = RECONNECT_AFTER;
        // one line per outage, not one per retry
        let mut reported = false;
        loop {
            let started = Instant::now();
            let Err(err) = watch(&state, &refresh, &mut reported, cx).await else {
                break;
            };
            if !reported {
                log::error!("bluez watcher: reconnecting: {err:#}");
                reported = true;
            }
            // unknown is the honest state while nothing is watching
            if !land(&state, None, cx) {
                break;
            }
            if started.elapsed() >= RECONNECT_RESET {
                backoff = RECONNECT_AFTER;
            }
            cx.background_executor().timer(backoff).await;
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
    })
    .detach();
}

/// One connection's worth of watching. Ok means the entity is gone.
async fn watch(
    state: &gpui::WeakEntity<SysMon>,
    refresh: &Receiver<()>,
    reported: &mut bool,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<()> {
    let signals = Connection::system().await?;
    let calls = Connection::system().await?;
    let bluez = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BLUEZ)?
        .build();
    // the daemon starting or stopping announces no objects
    let owner = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(DBUS)?
        .interface(DBUS)?
        .member("NameOwnerChanged")?
        .add_arg(BLUEZ)?
        .build();
    // subscribed before the first read: a change under it queues
    let mut changes = stream::or(
        MessageStream::for_match_rule(bluez, &signals, None).await?,
        MessageStream::for_match_rule(owner, &signals, None).await?,
    );
    let mut first = true;
    loop {
        let read = smol::future::or(read_state(&calls), async {
            smol::Timer::after(READ_TIMEOUT).await;
            anyhow::bail!("the read timed out")
        })
        .await?;
        if !land(state, read, cx) {
            return Ok(());
        }
        if first {
            log::info!("bluez watcher: watching");
            first = false;
        }
        *reported = false;

        let alive = smol::future::or(
            async {
                match changes.next().await {
                    Some(change) => change.map(|_| true).map_err(anyhow::Error::from),
                    None => anyhow::bail!("the signal stream ended"),
                }
            },
            async { Ok(refresh.recv().await.is_ok()) },
        )
        .await?;
        if !alive {
            return Ok(());
        }
        // swallow the rest of the burst: the read that follows covers
        // it, and anything later wakes the next pass
        smol::future::or(
            async { while let Some(Ok(_)) = changes.next().await {} },
            async {
                smol::Timer::after(QUIET_WINDOW).await;
            },
        )
        .await;
    }
}

/// The whole state in one call; None is no daemon or no adapter. The
/// owner check comes first because calling an absent name would have
/// the bus start it.
async fn read_state(calls: &Connection) -> anyhow::Result<Option<BluetoothState>> {
    let running: bool = calls
        .call_method(
            Some(DBUS),
            "/org/freedesktop/DBus",
            Some(DBUS),
            "NameHasOwner",
            &BLUEZ,
        )
        .await?
        .body()
        .deserialize()?;
    if !running {
        return Ok(None);
    }
    let reply = calls
        .call_method(
            Some(BLUEZ),
            "/",
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )
        .await?;
    let objects: Objects = reply.body().deserialize()?;
    Ok(bluetooth_state(&objects))
}

/// Land a read. False means the entity is gone.
fn land(
    state: &gpui::WeakEntity<SysMon>,
    bluetooth: Option<BluetoothState>,
    cx: &mut gpui::AsyncApp,
) -> bool {
    state
        .update(cx, |sysmon, cx| {
            if sysmon.bluetooth != bluetooth {
                sysmon.bluetooth = bluetooth;
                cx.notify();
            }
        })
        .is_ok()
}

/// The first adapter (hci0 before hci1) and the devices under it.
fn bluetooth_state(objects: &Objects) -> Option<BluetoothState> {
    let (adapter, properties) = objects
        .iter()
        .filter_map(|(path, interfaces)| Some((path.as_str(), interfaces.get(ADAPTER)?)))
        .min_by_key(|(path, _)| *path)?;
    let enabled = flag(properties, "Powered");
    let mut devices: Vec<BluetoothDevice> = Vec::new();
    // a radio that is off lists nothing, though BlueZ remembers them
    if enabled {
        let prefix = format!("{adapter}/");
        devices = objects
            .iter()
            .filter(|(path, _)| path.as_str().starts_with(&prefix))
            .filter_map(|(_, interfaces)| device(interfaces))
            .collect();
        devices.sort_by(|a, b| {
            b.connected
                .cmp(&a.connected)
                .then(b.paired.cmp(&a.paired))
                .then(a.alias.to_lowercase().cmp(&b.alias.to_lowercase()))
                // the map's order is random: equal names must not
                // trade places between reads
                .then(a.mac.cmp(&b.mac))
        });
    }
    Some(BluetoothState { enabled, devices })
}

fn device(interfaces: &HashMap<String, Properties>) -> Option<BluetoothDevice> {
    let properties = interfaces.get(DEVICE)?;
    let mac = text(properties, "Address")?;
    Some(BluetoothDevice {
        alias: text(properties, "Alias").unwrap_or_else(|| mac.clone()),
        connected: flag(properties, "Connected"),
        paired: flag(properties, "Paired"),
        trusted: flag(properties, "Trusted"),
        battery: interfaces
            .get(BATTERY)
            .and_then(|battery| battery.get("Percentage"))
            .and_then(|value| value.downcast_ref::<u8>().ok()),
        mac,
    })
}

fn flag(properties: &Properties, key: &str) -> bool {
    properties
        .get(key)
        .and_then(|value| value.downcast_ref::<bool>().ok())
        .unwrap_or(false)
}

fn text(properties: &Properties, key: &str) -> Option<String> {
    properties
        .get(key)
        .and_then(|value| value.downcast_ref::<&str>().ok())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn add(objects: &mut Objects, path: &str, interface: &str, properties: &[(&str, Value)]) {
        objects
            .entry(OwnedObjectPath::try_from(path).unwrap())
            .or_default()
            .insert(
                interface.to_string(),
                properties
                    .iter()
                    .map(|(key, value)| (key.to_string(), value.try_to_owned().unwrap()))
                    .collect(),
            );
    }

    fn add_device(objects: &mut Objects, path: &str, mac: &str, alias: &str, on: bool) {
        add(
            objects,
            path,
            DEVICE,
            &[
                ("Address", mac.into()),
                ("Alias", alias.into()),
                ("Connected", on.into()),
                ("Paired", true.into()),
                ("Trusted", false.into()),
            ],
        );
    }

    #[test]
    fn no_adapter_is_unknown() {
        assert_eq!(bluetooth_state(&Objects::new()), None);
    }

    #[test]
    fn a_headset_reads_whole() {
        let mut objects = Objects::new();
        add(
            &mut objects,
            "/org/bluez/hci0",
            ADAPTER,
            &[("Powered", true.into())],
        );
        let path = "/org/bluez/hci0/dev_AA";
        add_device(&mut objects, path, "AA", "Headset", true);
        add(&mut objects, path, BATTERY, &[("Percentage", 80u8.into())]);
        // what hangs under a device is not one
        add(
            &mut objects,
            "/org/bluez/hci0/dev_AA/sep2/fd0",
            "org.bluez.MediaTransport1",
            &[("State", "idle".into())],
        );
        assert_eq!(
            bluetooth_state(&objects),
            Some(BluetoothState {
                enabled: true,
                devices: vec![BluetoothDevice {
                    mac: "AA".into(),
                    alias: "Headset".into(),
                    connected: true,
                    paired: true,
                    trusted: false,
                    battery: Some(80),
                }],
            })
        );
    }

    #[test]
    fn a_radio_that_is_off_lists_nothing() {
        let mut objects = Objects::new();
        add(
            &mut objects,
            "/org/bluez/hci0",
            ADAPTER,
            &[("Powered", false.into())],
        );
        add_device(
            &mut objects,
            "/org/bluez/hci0/dev_AA",
            "AA",
            "Headset",
            false,
        );
        assert_eq!(
            bluetooth_state(&objects),
            Some(BluetoothState {
                enabled: false,
                devices: Vec::new(),
            })
        );
    }

    #[test]
    fn the_first_adapter_speaks_for_its_own_devices() {
        let mut objects = Objects::new();
        // hci1's power and devices are not hci0's, and neither are
        // those of an adapter whose name only starts the same
        for (adapter, powered) in [("hci0", true), ("hci1", false), ("hci01", true)] {
            let path = format!("/org/bluez/{adapter}");
            add(&mut objects, &path, ADAPTER, &[("Powered", powered.into())]);
            add_device(
                &mut objects,
                &format!("{path}/dev_X"),
                adapter,
                adapter,
                false,
            );
        }
        let state = bluetooth_state(&objects).unwrap();
        assert!(state.enabled);
        assert_eq!(state.devices.len(), 1);
        assert_eq!(state.devices[0].mac, "hci0");
    }

    #[test]
    fn connected_devices_lead_and_ties_hold_still() {
        let mut objects = Objects::new();
        add(
            &mut objects,
            "/org/bluez/hci0",
            ADAPTER,
            &[("Powered", true.into())],
        );
        for (mac, alias, on) in [
            ("C", "mouse", false),
            ("B", "Mouse", false),
            ("A", "zebra", true),
        ] {
            add_device(
                &mut objects,
                &format!("/org/bluez/hci0/dev_{mac}"),
                mac,
                alias,
                on,
            );
        }
        let state = bluetooth_state(&objects).unwrap();
        let order: Vec<&str> = state.devices.iter().map(|d| d.mac.as_str()).collect();
        assert_eq!(order, ["A", "B", "C"]);
    }

    #[test]
    fn missing_and_mistyped_properties_fall_back() {
        let mut objects = Objects::new();
        add(
            &mut objects,
            "/org/bluez/hci0",
            ADAPTER,
            &[("Powered", true.into())],
        );
        let path = "/org/bluez/hci0/dev_AA";
        add(
            &mut objects,
            path,
            DEVICE,
            &[("Address", "AA".into()), ("Connected", "yes".into())],
        );
        add(
            &mut objects,
            path,
            BATTERY,
            &[("Percentage", "full".into())],
        );
        // a device with no address cannot be acted on
        add(
            &mut objects,
            "/org/bluez/hci0/dev_BB",
            DEVICE,
            &[("Alias", "Ghost".into())],
        );
        let state = bluetooth_state(&objects).unwrap();
        assert_eq!(state.devices.len(), 1);
        assert_eq!(state.devices[0].alias, "AA");
        assert!(!state.devices[0].connected);
        assert_eq!(state.devices[0].battery, None);
    }
}

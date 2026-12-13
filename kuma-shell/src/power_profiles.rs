//! The power profile over D-Bus, from power-profiles-daemon: its
//! property-change signal is the reason to read, and a write is a
//! property set. Every read takes the live value, so a burst or a
//! missed detail costs nothing.
//!
//! Only the shell's first read may start the daemon, as
//! `powerprofilesctl` did. After that a daemon someone stopped stays
//! stopped: the state is unknown until its name is back on the bus.

use std::time::{Duration, Instant};

use futures_lite::{StreamExt, stream};
use smol::channel::Receiver;
use zbus::message::Type;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

use crate::sysmon::{PowerProfile, SysMon};

const SERVICE: &str = "org.freedesktop.UPower.PowerProfiles";
const PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
/// The interface shares the service's name.
const INTERFACE: &str = SERVICE;
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const ACTIVE: &str = "ActiveProfile";
const DBUS: &str = "org.freedesktop.DBus";

/// A call past this is a wedged daemon (or one that will not start).
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const RECONNECT_AFTER: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// A watch that lasted this long was healthy: its end starts the
/// backoff over.
const RECONNECT_RESET: Duration = Duration::from_secs(60);

/// Keep the watch up for the life of the shell. `refresh` asks for a
/// read now; it closes with the entity, and that ends the watch.
pub fn spawn(state: gpui::WeakEntity<SysMon>, refresh: Receiver<()>, cx: &mut gpui::App) {
    cx.spawn(async move |cx| {
        let mut backoff = RECONNECT_AFTER;
        // one line per outage, not one per retry
        let mut reported = false;
        let mut may_start = true;
        loop {
            let started = Instant::now();
            let Err(err) = watch(&state, &refresh, &mut may_start, &mut reported, cx).await else {
                break;
            };
            if !reported {
                log::error!("power profile watcher: reconnecting: {err:#}");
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
    may_start: &mut bool,
    reported: &mut bool,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<()> {
    let bus = Connection::system().await?;
    let changed = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(SERVICE)?
        .path(PATH)?
        .interface(PROPERTIES)?
        .member("PropertiesChanged")?
        .build();
    let owner = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(DBUS)?
        .interface(DBUS)?
        .member("NameOwnerChanged")?
        .add_arg(SERVICE)?
        .build();
    // subscribed before the first read: a change under it queues
    let mut changes = stream::or(
        MessageStream::for_match_rule(changed, &bus, None).await?,
        MessageStream::for_match_rule(owner, &bus, None).await?,
    );
    let mut first = true;
    loop {
        // spent by the attempt, not by its success: a daemon that
        // cannot start is not asked to again
        let start = std::mem::take(may_start);
        let read = timed(read_profile(&bus, start)).await?;
        if !land(state, read, cx) {
            return Ok(());
        }
        if first {
            log::info!("power profile watcher: watching");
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
    }
}

/// The active profile. None is no daemon, or a profile the shell has
/// no name for.
async fn read_profile(bus: &Connection, may_start: bool) -> anyhow::Result<Option<PowerProfile>> {
    if !may_start {
        let running: bool = bus
            .call_method(
                Some(DBUS),
                "/org/freedesktop/DBus",
                Some(DBUS),
                "NameHasOwner",
                &SERVICE,
            )
            .await?
            .body()
            .deserialize()?;
        if !running {
            return Ok(None);
        }
    }
    let reply = bus
        .call_method(
            Some(SERVICE),
            PATH,
            Some(PROPERTIES),
            "Get",
            &(INTERFACE, ACTIVE),
        )
        .await;
    match reply {
        Ok(reply) => {
            let value: OwnedValue = reply.body().deserialize()?;
            Ok(value
                .downcast_ref::<&str>()
                .ok()
                .and_then(PowerProfile::parse))
        }
        // the bus answered for it: not installed, would not start, or
        // left between the check and the call. Its name appearing is
        // the next reason to read.
        Err(zbus::Error::MethodError(name, detail, _)) => {
            log::info!(
                "power profile: no reading: {name} {}",
                detail.unwrap_or_default()
            );
            Ok(None)
        }
        Err(err) => Err(err.into()),
    }
}

/// Switch the profile. The daemon's own change signal lands the new
/// state.
pub async fn set(profile: PowerProfile) -> anyhow::Result<()> {
    timed(async {
        let bus = Connection::system().await?;
        bus.call_method(
            Some(SERVICE),
            PATH,
            Some(PROPERTIES),
            "Set",
            &(INTERFACE, ACTIVE, Value::from(profile.as_str())),
        )
        .await?;
        Ok(())
    })
    .await
}

async fn timed<T>(call: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    smol::future::or(call, async {
        smol::Timer::after(CALL_TIMEOUT).await;
        anyhow::bail!("power-profiles-daemon did not answer")
    })
    .await
}

/// Land a read. False means the entity is gone.
fn land(
    state: &gpui::WeakEntity<SysMon>,
    profile: Option<PowerProfile>,
    cx: &mut gpui::AsyncApp,
) -> bool {
    state
        .update(cx, |sysmon, cx| {
            if sysmon.power_profile != profile {
                sysmon.power_profile = profile;
                cx.notify();
            }
        })
        .is_ok()
}

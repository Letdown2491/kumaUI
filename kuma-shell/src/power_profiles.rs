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
            let wait = reconnect_wait(backoff, started.elapsed());
            cx.background_executor().timer(wait).await;
            backoff = (wait * 2).min(RECONNECT_MAX);
        }
    })
    .detach();
}

/// How long to wait before watching again: `backoff`, unless the watch
/// that ended had `lasted` long enough to be healthy.
fn reconnect_wait(backoff: Duration, lasted: Duration) -> Duration {
    if lasted >= RECONNECT_RESET {
        RECONNECT_AFTER
    } else {
        backoff
    }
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

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// The bus, as far as a read asks it.
    struct Bus {
        running: bool,
    }

    #[zbus::interface(name = "org.freedesktop.DBus")]
    impl Bus {
        #[zbus(name = "NameHasOwner")]
        fn name_has_owner(&self, name: &str) -> bool {
            assert_eq!(name, SERVICE);
            self.running
        }
    }

    /// The daemon. `asked` counts its reads, since on a real bus a read
    /// is what starts it.
    struct Daemon {
        profile: &'static str,
        asked: Arc<AtomicU32>,
    }

    #[zbus::interface(name = "org.freedesktop.UPower.PowerProfiles")]
    impl Daemon {
        #[zbus(property)]
        fn active_profile(&self) -> &str {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.profile
        }
    }

    /// What a read finds, and how often it asked the daemon. No daemon
    /// is one that is not installed.
    fn read(
        running: bool,
        may_start: bool,
        profile: Option<&'static str>,
    ) -> (Option<PowerProfile>, u32) {
        smol::block_on(async {
            let asked = Arc::new(AtomicU32::new(0));
            let (ours, theirs) = UnixStream::pair().unwrap();
            let guid = zbus::Guid::generate();
            let mut server = zbus::connection::Builder::async_io_unix_stream(theirs)
                .server(guid)
                .unwrap()
                .p2p()
                .serve_at("/org/freedesktop/DBus", Bus { running })
                .unwrap();
            if let Some(profile) = profile {
                let asked = asked.clone();
                server = server.serve_at(PATH, Daemon { profile, asked }).unwrap();
            }
            let client = zbus::connection::Builder::async_io_unix_stream(ours).p2p();
            let (_server, client) = smol::future::try_zip(server.build(), client.build())
                .await
                .unwrap();
            let found = timed(read_profile(&client, may_start)).await.unwrap();
            (found, asked.load(Ordering::SeqCst))
        })
    }

    #[test]
    fn a_stopped_daemon_stays_stopped() {
        // only the first read may start it
        assert_eq!(read(false, false, Some("balanced")), (None, 0));
        assert_eq!(
            read(false, true, Some("balanced")),
            (Some(PowerProfile::Balanced), 1)
        );
        assert_eq!(
            read(true, false, Some("power-saver")),
            (Some(PowerProfile::PowerSaver), 1)
        );
    }

    #[test]
    fn no_daemon_or_a_profile_without_a_name_reads_as_unknown() {
        assert_eq!(read(false, true, None), (None, 0));
        assert_eq!(read(true, false, Some("turbo")), (None, 1));
    }

    #[test]
    fn only_a_healthy_watch_starts_the_waits_over() {
        let long = Duration::from_secs(16);
        assert_eq!(reconnect_wait(long, Duration::from_secs(2)), long);
        assert_eq!(reconnect_wait(long, RECONNECT_RESET), RECONNECT_AFTER);
    }
}

//! The idle watcher: one Wayland connection speaking ext-idle-notify-v1,
//! two clocks (the lock's and the monitors') and a bridge that hands
//! what fires to the main loop.
//!
//! This is the third clause of the swayidle line the shell replaced
//! (lock at 15 minutes, screens off a minute later, lock before
//! sleep; the last of those rides logind in `lock.rs`). The
//! compositor owns idleness: every app's own idle-inhibit (a video
//! playing, a download bar) counts as activity, which a screen-blanker
//! polling input cannot see and exactly why the protocol exists.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use std::os::fd::AsRawFd;

use gpui::{App, AppContext, Entity};
use smol::channel::{Sender, unbounded};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry, wl_seat::WlSeat},
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{Event as NotificationEvent, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};

use crate::keep_awake::KeepAwake;
use crate::lock;
use crate::settings::{IdleSettings, Settings};

/// How often the watcher's loop wakes to check its generation: a
/// settings change retires the watcher within this bound, because a
/// blocking Wayland dispatch cannot be interrupted from outside.
const LOOP_TICK_MS: i32 = 500;

/// Which clock fired.
#[derive(Clone, Copy, Debug)]
pub enum IdleEvent {
    /// The lock timeout was reached.
    Lock,
    /// The monitor timeout was reached: DPMS off, niri powers the
    /// monitors back on at the next input.
    ScreenOff,
}

/// The watcher's version tag. New timeouts bump the counter and spawn a
/// fresh watcher, if any are on. Every watcher carries the value it was
/// minted with and exits when the counter moves. So do its events: one
/// still waiting by then is ignored.
type Generation = Arc<AtomicU64>;

/// In seconds. 0 is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Timeouts {
    lock: u64,
    screen_off: u64,
}

impl Timeouts {
    /// Keep awake turns both off, and leaves the settings alone.
    fn new(idle: IdleSettings, awake: bool) -> Self {
        if awake {
            return Self::default();
        }
        Self {
            lock: idle.lock_timeout,
            screen_off: idle.screen_off_timeout,
        }
    }
}

/// The timeouts in use, and the watcher they belong to.
#[derive(Default)]
struct Clocks {
    timeouts: Timeouts,
    generation: Generation,
}

impl Clocks {
    /// Retire the old watcher if the timeouts changed. The new one's
    /// stamp, if it has anything to watch.
    fn change(&mut self, timeouts: Timeouts) -> Option<u64> {
        if timeouts == self.timeouts {
            return None;
        }
        self.timeouts = timeouts;
        let stamp = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        (timeouts != Timeouts::default()).then_some(stamp)
    }

    fn is_current(&self, stamp: u64) -> bool {
        self.generation.load(Ordering::Relaxed) == stamp
    }
}

/// Start the idle watcher against the current settings, and keep it on
/// the settings' timeouts across changes. Keep awake pauses it: a new
/// watcher starts both clocks from zero when that ends, even if nobody
/// is there, since the compositor counts from when it is asked.
///
/// The Wayland connection lives on a plain thread (it touches no GUI
/// state); what fires comes back through a channel to the main loop.
pub fn run(
    settings: &Entity<Settings>,
    lock: &Entity<lock::LockState>,
    awake: &Entity<KeepAwake>,
    cx: &mut App,
) {
    let (tx, rx) = unbounded::<(u64, IdleEvent)>();
    let clocks = Rc::new(RefCell::new(Clocks::default()));

    // Only a change to the timeouts in use starts a new watcher, so an
    // unrelated setting, or an idle time changed during Keep awake, does
    // not restart the clocks.
    let update = {
        let (settings, awake, clocks) = (settings.clone(), awake.clone(), clocks.clone());
        Rc::new(move |cx: &App| {
            let timeouts = Timeouts::new(settings.read(cx).idle, awake.read(cx).is_on());
            let mut clocks = clocks.borrow_mut();
            if let Some(stamp) = clocks.change(timeouts) {
                spawn_watcher_with(stamp, timeouts, clocks.generation.clone(), tx.clone());
            }
        })
    };
    update(cx);
    let on_settings = update.clone();
    cx.observe(settings, move |_, cx: &mut App| on_settings(cx))
        .detach();
    cx.observe(awake, move |_, cx: &mut App| update(cx))
        .detach();

    let lock = lock.clone();
    cx.spawn(async move |cx| {
        while let Ok((stamp, event)) = rx.recv().await {
            if !clocks.borrow().is_current(stamp) {
                continue;
            }
            cx.update(|cx| match event {
                IdleEvent::Lock => lock::engage(&lock, cx),
                IdleEvent::ScreenOff => cx
                    .background_spawn(async {
                        // the adapter seam routes the blank: niri's
                        // action on niri, sway's DPMS power off on
                        // sway. A compositor with neither socket
                        // would reach this every timeout, so the
                        // first failure says so in the journal and
                        // the rest stay quiet.
                        if let Err(err) = crate::session::power_off_monitors() {
                            static WARNED: AtomicBool = AtomicBool::new(false);
                            if !WARNED.swap(true, Ordering::Relaxed) {
                                log::warn!("monitor power-off unavailable: {err:#}");
                            }
                        }
                    })
                    .detach(),
            });
        }
    })
    .detach();
}

fn spawn_watcher_with(
    stamp: u64,
    timeouts: Timeouts,
    generation: Generation,
    tx: Sender<(u64, IdleEvent)>,
) {
    std::thread::Builder::new()
        .name("kuma-idle".into())
        .spawn(move || {
            if let Err(err) = watch(timeouts, generation, stamp, tx) {
                log::error!("idle watcher stopped: {err:#}");
            }
        })
        .expect("spawn kuma-idle thread");
}

fn watch(
    timeouts: Timeouts,
    generation: Generation,
    stamp: u64,
    tx: Sender<(u64, IdleEvent)>,
) -> anyhow::Result<()> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<IdleApp>(&connection)?;
    let qh = queue.handle();
    let manager: ExtIdleNotifierV1 = globals.bind(&qh, 1..=1, ()).map_err(|_| {
        anyhow::anyhow!("the compositor does not advertise ext-idle-notify-v1; idle locking is off")
    })?;
    // The notification is tied to a seat; idleness is input idleness,
    // and the seat is where input lands. Version 1 keeps the seat's
    // own events (capabilities) boring.
    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|_| {
        anyhow::anyhow!("the compositor does not advertise wl_seat; idle locking is off")
    })?;

    // One notification object per clause; the data slot tells the
    // dispatch which clock fired. A timeout of 0 means the clause is
    // off and gets no object at all.
    if timeouts.lock > 0 {
        manager.get_idle_notification(
            (timeouts.lock.min(u32::MAX as u64 / 1000) * 1000) as u32,
            &seat,
            &qh,
            IdleKind::Lock,
        );
    }
    if timeouts.screen_off > 0 {
        manager.get_idle_notification(
            (timeouts.screen_off.min(u32::MAX as u64 / 1000) * 1000) as u32,
            &seat,
            &qh,
            IdleKind::ScreenOff,
        );
    }

    let mut watch = IdleApp { stamp, tx };
    loop {
        queue.dispatch_pending(&mut watch)?;
        connection.flush()?;
        if generation.load(Ordering::Relaxed) != stamp {
            return Ok(());
        }
        // Wait for Wayland events, but no longer than a tick: the only
        // thing that can retire this thread is noticing its generation
        // moved, and a blocking dispatch would never look.
        match connection.prepare_read() {
            Some(guard) => {
                let mut fds = [libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                }];
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, LOOP_TICK_MS) };
                if ready > 0 {
                    guard.read()?;
                }
            }
            None => {
                // Events are already queued; the next dispatch_pending
                // takes them.
                std::thread::sleep(std::time::Duration::from_millis(LOOP_TICK_MS as u64));
            }
        }
    }
}

struct IdleApp {
    stamp: u64,
    tx: Sender<(u64, IdleEvent)>,
}

#[derive(Clone, Copy, Debug)]
enum IdleKind {
    Lock,
    ScreenOff,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for IdleApp {
    fn event(
        _state: &mut Self,
        _registry: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _connection: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        // Globals past the init roundtrip are of no interest here.
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for IdleApp {
    fn event(
        _state: &mut Self,
        _notifier: &ExtIdleNotifierV1,
        _event: <ExtIdleNotifierV1 as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        // The notifier has no events.
    }
}

impl Dispatch<WlSeat, ()> for IdleApp {
    fn event(
        _state: &mut Self,
        _seat: &WlSeat,
        _event: <WlSeat as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        // capabilities and name: nothing this watcher does with them.
    }
}

impl Dispatch<ExtIdleNotificationV1, IdleKind> for IdleApp {
    fn event(
        state: &mut Self,
        _notification: &ExtIdleNotificationV1,
        event: NotificationEvent,
        data: &IdleKind,
        _connection: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            NotificationEvent::Idled => {
                // The receiver outlives every watcher; a failure would
                // mean the main loop is gone, and then so is the shell.
                let event = match data {
                    IdleKind::Lock => IdleEvent::Lock,
                    IdleKind::ScreenOff => IdleEvent::ScreenOff,
                };
                let _ = state.tx.try_send((state.stamp, event));
            }
            // Activity: the notification re-arms itself; the next idle
            // stretch fires again. Nothing to do.
            NotificationEvent::Resumed => {}
            // The generated enum is non-exhaustive (future protocol
            // versions may add events); unknown ones mean nothing here.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle(lock_timeout: u64) -> IdleSettings {
        IdleSettings {
            lock_timeout,
            ..IdleSettings::default()
        }
    }

    #[test]
    fn keep_awake_pauses_both_clocks_and_ignores_their_waiting_events() {
        let mut clocks = Clocks::default();
        let first = clocks.change(Timeouts::new(idle(900), false)).unwrap();
        assert!(clocks.is_current(first));

        assert_eq!(
            clocks.change(Timeouts::new(idle(900), true)),
            None,
            "nothing to watch"
        );
        assert!(!clocks.is_current(first));

        let second = clocks.change(Timeouts::new(idle(900), false)).unwrap();
        assert!(clocks.is_current(second) && !clocks.is_current(first));
    }

    #[test]
    fn idle_times_changed_during_keep_awake_wait_for_it_to_end() {
        let mut clocks = Clocks::default();
        clocks.change(Timeouts::new(idle(900), true));
        assert_eq!(clocks.change(Timeouts::new(idle(60), true)), None);
        assert!(clocks.change(Timeouts::new(idle(60), false)).is_some());
        assert_eq!(clocks.timeouts.lock, 60);
    }

    #[test]
    fn other_settings_do_not_restart_the_clocks() {
        let mut clocks = Clocks::default();
        let stamp = clocks.change(Timeouts::new(idle(900), false)).unwrap();
        let mut other = idle(900);
        other.lock_before_suspend = !other.lock_before_suspend;
        assert_eq!(clocks.change(Timeouts::new(other, false)), None);
        assert!(clocks.is_current(stamp));
    }
}

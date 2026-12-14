//! Keep awake (#180): stops the screen from locking or turning off when
//! idle, for a while or until it is turned off. `idle.rs` pauses its
//! timers while it is on. It does not prevent sleep. Locking turns it
//! off, and it is never saved, so the shell always starts with it off.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, SystemTime};

use gpui::{App, AppContext, Context, Entity, Task};
use smol::Async;

use crate::lock::LockState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Length {
    OneHour,
    TwoHours,
    UntilTurnedOff,
}

impl Length {
    pub const ALL: [Length; 3] = [Length::OneHour, Length::TwoHours, Length::UntilTurnedOff];

    pub fn label(self) -> &'static str {
        match self {
            Length::OneHour => "1 hour",
            Length::TwoHours => "2 hours",
            Length::UntilTurnedOff => "Until I turn it off",
        }
    }

    fn limit(self) -> Option<Duration> {
        match self {
            Length::OneHour => Some(Duration::from_secs(60 * 60)),
            Length::TwoHours => Some(Duration::from_secs(2 * 60 * 60)),
            Length::UntilTurnedOff => None,
        }
    }
}

struct On {
    length: Length,
    /// When it ends, to show. The timer is what ends it.
    until: Option<SystemTime>,
    /// Waits for the end. Dropping it stops that.
    _end: Option<Task<()>>,
}

pub struct KeepAwake {
    lock: Entity<LockState>,
    on: Option<On>,
}

impl KeepAwake {
    pub fn is_on(&self) -> bool {
        self.on.is_some()
    }

    pub fn length(&self) -> Option<Length> {
        self.on.as_ref().map(|on| on.length)
    }

    /// "Off", "On", or "Until 3:05 PM".
    pub fn status(&self, twelve_hour: bool) -> String {
        match &self.on {
            None => "Off".into(),
            Some(On { until: None, .. }) => "On".into(),
            Some(On {
                until: Some(until), ..
            }) => until_label(*until, twelve_hour),
        }
    }

    /// Start, or start again with another length.
    pub fn turn_on(&mut self, length: Length, cx: &mut Context<Self>) {
        if self.lock.read(cx).is_locked() {
            return;
        }
        let mut until = None;
        let mut end = None;
        if let Some(limit) = length.limit() {
            // without its timer it would never end
            let timer = match EndTimer::start(limit) {
                Ok(timer) => timer,
                Err(err) => {
                    log::error!("keep awake: no timer: {err}");
                    crate::osd::say("Keep awake couldn't be turned on", cx);
                    return;
                }
            };
            until = Some(SystemTime::now() + limit);
            end = Some(cx.spawn(async move |this, cx| {
                if let Err(err) = timer.ended().await {
                    log::error!("keep awake: ending early, its timer failed: {err}");
                }
                let _ = this.update(cx, |this, cx| this.turn_off(cx));
            }));
        }
        log::info!("keep awake: on ({})", length.label());
        self.on = Some(On {
            length,
            until,
            _end: end,
        });
        cx.notify();
    }

    pub fn turn_off(&mut self, cx: &mut Context<Self>) {
        if self.on.take().is_some() {
            log::info!("keep awake: off");
            cx.notify();
        }
    }

    /// One click. An hour, so that one left on ends by itself.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.is_on() {
            self.turn_off(cx);
        } else {
            self.turn_on(Length::OneHour, cx);
        }
    }
}

fn until_label(until: SystemTime, twelve_hour: bool) -> String {
    let until = jiff::Timestamp::try_from(until).unwrap_or_else(|_| jiff::Timestamp::now());
    let time = crate::clock::time_label(&crate::clock::local(until), twelve_hour);
    format!("Until {time}")
}

pub fn start(lock: &Entity<LockState>, cx: &mut App) -> Entity<KeepAwake> {
    let state = cx.new(|_| KeepAwake {
        lock: lock.clone(),
        on: None,
    });
    cx.set_global(Shared(state.clone()));
    // or the lock screen would stay lit
    let awake = state.clone();
    cx.observe(lock, move |lock, cx| {
        if lock.read(cx).is_locked() {
            awake.update(cx, |awake, cx| awake.turn_off(cx));
        }
    })
    .detach();
    state
}

struct Shared(Entity<KeepAwake>);

impl gpui::Global for Shared {}

pub fn shared(cx: &App) -> Option<Entity<KeepAwake>> {
    cx.try_global::<Shared>().map(|shared| shared.0.clone())
}

/// For the shortcut: the panel may be closed, and the cup not on the bar.
pub fn toggle_and_say(cx: &mut App) {
    let Some(awake) = shared(cx) else { return };
    let before = awake.read(cx).is_on();
    awake.update(cx, |awake, cx| awake.toggle(cx));
    // while locked, or without a timer, it stays off
    if awake.read(cx).is_on() != before {
        let status = awake.read(cx).status(crate::panel::twelve_hour(cx));
        crate::osd::say_keep_awake(status, cx);
    }
}

/// Goes off once. It counts time asleep, which the timers in gpui and
/// smol do not. If it would have gone off during sleep, it does on waking.
struct EndTimer(Async<OwnedFd>);

impl EndTimer {
    fn start(after: Duration) -> io::Result<Self> {
        // SAFETY: a plain call. The descriptor it returns is checked, and
        // nothing else owns it.
        let fd = unsafe {
            let fd =
                libc::timerfd_create(libc::CLOCK_BOOTTIME, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        // SAFETY: all zeros is a valid itimerspec.
        let mut spec: libc::itimerspec = unsafe { std::mem::zeroed() };
        spec.it_value.tv_sec = after.as_secs() as libc::time_t;
        spec.it_value.tv_nsec = after.subsec_nanos() as _;
        // SAFETY: the descriptor is open, `spec` outlives the call, and
        // the old value is not asked for.
        if unsafe { libc::timerfd_settime(fd.as_raw_fd(), 0, &spec, std::ptr::null_mut()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(Async::new(fd)?))
    }

    async fn ended(&self) -> io::Result<()> {
        self.0.readable().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_have_their_limits() {
        let hours = |length: Length| length.limit().map(|limit| limit.as_secs() / 3600);
        assert_eq!(Length::ALL.map(hours), [Some(1), Some(2), None]);
    }

    #[test]
    fn the_end_follows_the_clock_setting() {
        let until = crate::clock::now()
            .with()
            .date(jiff::civil::date(2026, 11, 30))
            .time(jiff::civil::time(15, 5, 0, 0))
            .build()
            .unwrap();
        let until = SystemTime::from(until);
        assert_eq!(until_label(until, true), "Until 3:05 PM");
        assert_eq!(until_label(until, false), "Until 15:05");
    }

    #[test]
    fn the_timer_ends_once_its_time_is_up() {
        let before = std::time::Instant::now();
        let timer = EndTimer::start(Duration::from_millis(50)).unwrap();
        smol::block_on(timer.ended()).unwrap();
        assert!(before.elapsed() >= Duration::from_millis(50));
    }

    #[test]
    fn the_timer_counts_time_asleep() {
        let timer = EndTimer::start(Duration::from_secs(3600)).unwrap();
        let path = format!("/proc/self/fdinfo/{}", timer.0.as_raw_fd());
        let info = std::fs::read_to_string(path).unwrap();
        let clock = format!("clockid: {}", libc::CLOCK_BOOTTIME);
        assert!(info.lines().any(|line| line == clock), "{info}");
    }
}

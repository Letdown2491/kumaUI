//! The battery threshold notifier: the shell's absorption of the image's
//! kuma-battery-watch script (the end state kumaOS#80 records, the first
//! thing to go when the shell grew threshold notifications). The contract
//! is the script's: warn at 15% (normal) and 5% (critical, "Plug in
//! now."), only while discharging, once per band, re-armed by any plug;
//! a session that opens at 12% on battery warns on the first read; a
//! desktop without a battery never sees a notice.
//!
//! The road is the kernel's power_supply uevents (`uevent.rs`), with a
//! sysfs safety read every 300 seconds: a real driver announced the
//! unplug and then stayed SILENT through a whole capacity band (76 down
//! to 15 percent emitted nothing), so a pure event loop would sleep
//! through the threshold it exists to catch. One listener lives across
//! every wake. The script's shape (a `udevadm monitor` whose death was
//! the poll) did not survive the move in here: each event started
//! another monitor while the older ones lived out their 300 seconds.
//! With no listener the floor is a 60-second check, and each check
//! tries to open one again. The warned state rides this loop; the shell
//! is single-instance per session, so the script's flock has no job
//! here.

use std::time::Duration;

use chrono::Local;
use gpui::{App, AppContext, BackgroundExecutor, Entity};

use crate::notifications::{Notification, NotificationState, Urgency};
use crate::sysmon::{Battery, read_battery};
use crate::uevent::Changes;

/// The low band's floor: at or below this while discharging, warn.
const LOW: u8 = 15;
/// The critical band's floor: it wins over low, whatever fired first.
const CRITICAL: u8 = 5;
/// The safety read's cadence while the listener is healthy (the
/// script's `timeout 300`).
const SAFETY_READ: Duration = Duration::from_secs(300);
/// The cadence with no listener.
const FALLBACK_POLL: Duration = Duration::from_secs(60);
/// How long an event settles before the read. A plug emits a burst
/// across several supplies, and this also caps the read rate at one a
/// second, should a driver answer reads with events of its own.
const SETTLE: Duration = Duration::from_secs(1);

/// Which band fired last: the warn-once memory (the script's `warned`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Warned {
    #[default]
    Fresh,
    Low,
    Critical,
}

/// What a reading asks the shell to show, carrying the capacity it read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice {
    Low(u8),
    Critical(u8),
}

/// One step of the machine, pure and unit-testable: a reading in, the
/// new warning state and any notice out. Anything not Discharging
/// clears the state (a replug re-warns on the way back down); a missing
/// battery changes nothing, the script's early return, so a desktop
/// stays silent; critical wins over low, and a fired band stays quiet
/// until re-armed.
fn evaluate(battery: Option<Battery>, warned: Warned) -> (Warned, Option<Notice>) {
    let Some(battery) = battery else {
        return (warned, None);
    };
    // `on_ac` is parse_battery_status's "not Discharging": Charging,
    // Not charging (plugged, held at a charge threshold), Full, and
    // Unknown all re-arm here, exactly the script's
    // `status != Discharging` branch.
    if battery.on_ac {
        return (Warned::Fresh, None);
    }
    if battery.percent <= CRITICAL && warned != Warned::Critical {
        (Warned::Critical, Some(Notice::Critical(battery.percent)))
    } else if battery.percent <= LOW && warned == Warned::Fresh {
        (Warned::Low, Some(Notice::Low(battery.percent)))
    } else {
        (warned, None)
    }
}

/// The notice as the daemon would have received it from notify-send:
/// the same summaries, the same sentence, the same urgencies.
fn notice_notification(notice: Notice) -> Notification {
    let (summary, body, urgency) = match notice {
        Notice::Low(percent) => (
            format!("Battery low: {percent}%"),
            String::new(),
            Urgency::Normal,
        ),
        Notice::Critical(percent) => (
            format!("Battery critical: {percent}%"),
            "Plug in now.".into(),
            Urgency::Critical,
        ),
    };
    Notification {
        id: 0,
        app_name: "kuma-shell".into(),
        icon: Some(crate::imaging::IconImage::Svg(std::sync::Arc::from(
            include_bytes!("../icons/battery.svg").as_ref(),
        ))),
        picture: None,
        summary,
        body,
        actions: Vec::new(),
        urgency,
        received_at: Local::now(),
        expire_timeout: -1,
        closed: false,
    }
}

/// Wait for the next reason to read the battery: a settled uevent
/// burst, or the safety read coming due. An error means the listener
/// is no good and the caller should drop it.
async fn next_wake(changes: &Changes, executor: &BackgroundExecutor) -> std::io::Result<()> {
    let changed = smol::future::or(
        async { changes.changed().await.map(|()| true) },
        async {
            executor.timer(SAFETY_READ).await;
            Ok(false)
        },
    )
    .await?;
    if changed {
        executor.timer(SETTLE).await;
        // before the caller's read, not after it: an event that lands
        // during the read must still wake the next pass
        changes.drain()?;
    }
    Ok(())
}

/// Start the notifier. It holds no windows and pushes through the
/// notification state, so a session that lost its outputs still warns:
/// the toast waits for surfaces to return, the history and unread
/// count land regardless, and the loop dies only when the state does
/// (the weak handle is the exit, the session's other loops' shape).
pub fn run(state: &Entity<NotificationState>, cx: &mut App) {
    let state = state.downgrade();
    cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        let mut warned = Warned::default();
        let mut changes: Option<Changes> = None;
        // one line per outage, not one per retry
        let mut reported = false;
        loop {
            // listen before reading, so a change during the read
            // queues instead of getting lost
            if changes.is_none() {
                match Changes::open("power_supply") {
                    Ok(opened) => changes = Some(opened),
                    Err(err) if !reported => {
                        log::error!("battery: no uevent listener, polling instead: {err}");
                        reported = true;
                    }
                    Err(_) => {}
                }
            }
            // the check first: the loop's first pass is the first read,
            // which is not an event. A session that opens at 12% on
            // battery warns now, not at the next capacity step the
            // driver cares to emit.
            let battery = cx.background_spawn(async { read_battery() }).await;
            let (next, notice) = evaluate(battery, warned);
            warned = next;
            if let Some(notice) = notice {
                log::info!("battery: {notice:?}");
                if state
                    .update(cx, |state, cx| state.push(notice_notification(notice), cx))
                    .is_err()
                {
                    break;
                }
            }
            let Some(listener) = &changes else {
                executor.timer(FALLBACK_POLL).await;
                continue;
            };
            match next_wake(listener, &executor).await {
                Ok(()) => reported = false,
                Err(err) => {
                    if !reported {
                        log::error!("battery: uevent listener failed, reopening: {err}");
                        reported = true;
                    }
                    changes = None;
                    // a listener that fails at once must not spin
                    executor.timer(FALLBACK_POLL).await;
                }
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discharging(percent: u8) -> Option<Battery> {
        Some(Battery {
            percent,
            charging: false,
            on_ac: false,
        })
    }

    fn on_ac(percent: u8) -> Option<Battery> {
        Some(Battery {
            percent,
            charging: true,
            on_ac: true,
        })
    }

    #[test]
    fn thresholds_match_the_script() {
        // above both bands, nothing
        assert_eq!(evaluate(discharging(16), Warned::Fresh), (Warned::Fresh, None));
        // at the floors and one step inside: the bands are <=
        assert_eq!(
            evaluate(discharging(15), Warned::Fresh),
            (Warned::Low, Some(Notice::Low(15)))
        );
        assert_eq!(
            evaluate(discharging(5), Warned::Fresh),
            (Warned::Critical, Some(Notice::Critical(5)))
        );
        // six is low, not critical
        assert_eq!(
            evaluate(discharging(6), Warned::Fresh),
            (Warned::Low, Some(Notice::Low(6)))
        );
    }

    #[test]
    fn warn_once_per_band() {
        let (warned, notice) = evaluate(discharging(14), Warned::Fresh);
        assert_eq!(notice, Some(Notice::Low(14)));
        // descending through the band emits one notice, not one per
        // capacity step
        assert_eq!(evaluate(discharging(13), warned), (Warned::Low, None));
        assert_eq!(evaluate(discharging(12), warned), (Warned::Low, None));
        // rising back out without a plug does not fire either
        assert_eq!(evaluate(discharging(16), warned), (Warned::Low, None));
    }

    #[test]
    fn low_escalates_to_critical() {
        let (warned, _) = evaluate(discharging(14), Warned::Fresh);
        assert_eq!(
            evaluate(discharging(4), warned),
            (Warned::Critical, Some(Notice::Critical(4)))
        );
        // and a fired critical band stays quiet below it
        let (warned, _) = evaluate(discharging(4), Warned::Fresh);
        assert_eq!(evaluate(discharging(2), warned), (Warned::Critical, None));
    }

    #[test]
    fn replug_re_arms() {
        let (warned, _) = evaluate(discharging(12), Warned::Fresh);
        // anything not Discharging clears the state: Charging, Not
        // charging, Full, Unknown all read as on_ac here
        assert_eq!(evaluate(on_ac(50), warned), (Warned::Fresh, None));
        // draining back through the band warns again
        assert_eq!(
            evaluate(discharging(14), Warned::Fresh),
            (Warned::Low, Some(Notice::Low(14)))
        );
    }

    #[test]
    fn first_read_warns_immediately() {
        // a session that opens at 12% on battery warns on the first
        // read, not at the next udev event
        assert_eq!(
            evaluate(discharging(12), Warned::Fresh),
            (Warned::Low, Some(Notice::Low(12)))
        );
        // and one that opens at 4% goes straight to critical
        assert_eq!(
            evaluate(discharging(4), Warned::Fresh),
            (Warned::Critical, Some(Notice::Critical(4)))
        );
    }

    #[test]
    fn no_battery_is_silent() {
        // a missing battery changes nothing (the script's early
        // return): no notice, and the state is not disturbed
        assert_eq!(evaluate(None, Warned::Fresh), (Warned::Fresh, None));
        assert_eq!(evaluate(None, Warned::Low), (Warned::Low, None));
    }

    #[test]
    fn notice_texts_match_the_script() {
        let low = notice_notification(Notice::Low(14));
        assert_eq!(low.summary, "Battery low: 14%");
        assert_eq!(low.body, "");
        assert_eq!(low.urgency, Urgency::Normal);
        let critical = notice_notification(Notice::Critical(4));
        assert_eq!(critical.summary, "Battery critical: 4%");
        assert_eq!(critical.body, "Plug in now.");
        assert_eq!(critical.urgency, Urgency::Critical);
    }
}

//! The notification center: a dbus daemon (org.freedesktop.Notifications)
//! hosted inside the shell, the state it feeds, and the seams panels and the
//! bar read from. No separate mako process: the shell *is* the daemon.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use gpui::{App, AppContext, Context, Entity};
use jiff::Timestamp;
use smol::channel::{Receiver, Sender, unbounded};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Str};

use crate::imaging::IconImage;
use crate::notification_art::{self, Sent};
use crate::settings::Settings;

const OBJECT_PATH: &str = "/org/freedesktop/Notifications";
/// The history cap: the list keeps the newest N.
const MAX_HISTORY: usize = 50;
/// Toast duration when the client leaves it to us (-1).
const DEFAULT_EXPIRE: Duration = Duration::from_secs(5);
/// The cap: clients may ask for anything (0 = never, 600000 = ten minutes),
/// but a toast banner hangs around for at most this long. A prompt is
/// the exception (`Notification::is_prompt`).
const MAX_EXPIRE: Duration = Duration::from_secs(5);
/// How many notifications may wait behind the visible toast before the
/// oldest queued one expires unread: a burst lands as a short queue,
/// not a parade (one visible + three waiting).
const TOAST_QUEUE_CAP: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Urgency {
    #[default]
    Low,
    Normal,
    Critical,
}

#[derive(Clone, Debug)]
pub struct Notification {
    pub id: u32,
    pub app_name: String,
    /// Its app's icon. None shows a bell (see `notification_art`).
    pub icon: Option<crate::imaging::IconImage>,
    /// A picture it came with, such as a contact's photo.
    pub picture: Option<crate::imaging::IconImage>,
    pub summary: String,
    pub body: String,
    /// (key, label) pairs, straight from the client.
    pub actions: Vec<(String, String)>,
    pub urgency: Urgency,
    pub received_at: Timestamp,
    /// The client's expire hint, milliseconds: -1 = our default, 0 = never.
    pub expire_timeout: i32,
    /// Closed signals fire once per notification; the toast timing a second
    /// close would confuse clients that already saw one.
    pub closed: bool,
}

impl Notification {
    /// A question someone is waiting on: it has buttons, and its client
    /// asked for it to stay until answered. Its toast never expires.
    /// Expiring one answers nothing: Blueman only logs the Closed, and
    /// the Bluetooth connection it was asking about goes unanswered.
    /// Without buttons there is nothing to wait for, so the cap holds.
    pub fn is_prompt(&self) -> bool {
        self.expire_timeout == 0
            && !self.closed
            && self.actions.iter().any(|(key, _)| key != "default")
    }

    /// Its toast has no clock: it is a prompt, or urgent and not yet
    /// closed. An urgent one stays until it is dismissed.
    pub fn stays(&self) -> bool {
        self.is_prompt() || (self.urgency == Urgency::Critical && !self.closed)
    }
}

/// daemon → state (via the app's event loop, like the niri stream)
enum DaemonEvent {
    Notify(Notification),
    CloseRequested(u32),
}

/// state → daemon task (dbus signal emission)
#[derive(Clone, Debug)]
enum SignalOut {
    /// NotificationClosed(id, reason): 1 expired, 2 dismissed, 3 close method
    Closed(u32, u32),
    /// ActionInvoked(id, key), then Closed(id, 2)
    Action(u32, String),
}

/// The most of a client's text the shell keeps, in bytes. The list holds
/// 50 notifications, but any program on the session bus can send one,
/// so each also has a size: what fits a card and then some.
const NAME_MAX: usize = 256;
const SUMMARY_MAX: usize = 1024;
const BODY_MAX: usize = 16 * 1024;

/// `text` cut to at most `max` bytes on a character boundary, with an
/// ellipsis to show it was cut.
fn clip(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max - '…'.len_utf8();
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

/// The daemon's dbus object. Methods park events on the channel and return
/// immediately; the state on the main thread does everything visible.
struct KumaDaemon {
    events: Sender<DaemonEvent>,
    next_id: AtomicU32,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl KumaDaemon {
    async fn notify(
        &mut self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        // 0 means "no id"; a replaces_id reuses the client's id
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            self.next_id.fetch_add(1, Ordering::Relaxed) + 1
        };
        // off the dispatch thread: the first call reads every installed
        // app and walks the whole icon theme
        let sent = Sent::new(&app_name, &app_icon, &hints);
        let (icon, picture) = smol::unblock(move || notification_art::load(&sent)).await;
        let notification = Notification {
            id,
            app_name: clip(app_name, NAME_MAX),
            icon,
            picture,
            summary: clip(summary, SUMMARY_MAX),
            body: clip(body, BODY_MAX),
            actions: parse_actions(&actions),
            urgency: urgency_from_hints(&hints),
            received_at: Timestamp::now(),
            expire_timeout,
            closed: false,
        };
        let _ = self.events.try_send(DaemonEvent::Notify(notification));
        id
    }

    async fn close_notification(&mut self, id: u32) {
        let _ = self.events.try_send(DaemonEvent::CloseRequested(id));
    }

    async fn get_capabilities(&self) -> Vec<&'static str> {
        vec!["actions", "body", "icon-static"]
    }

    async fn get_server_information(&self) -> (String, String, String, String) {
        (
            "kuma-shell".into(),
            "kuma".into(),
            "0.1".into(),
            "1.2".into(),
        )
    }

    #[zbus(signal)]
    async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        id: u32,
        action_key: String,
    ) -> zbus::Result<()>;
}

/// The client's flat (key, label, key, label…) list → pairs.
fn parse_actions(actions: &[String]) -> Vec<(String, String)> {
    actions
        .chunks(2)
        .filter(|chunk| chunk.len() == 2)
        .map(|chunk| (chunk[0].clone(), chunk[1].clone()))
        .collect()
}

fn urgency_from_hints(hints: &HashMap<String, OwnedValue>) -> Urgency {
    // the spec sends urgency as a byte (0 low, 1 normal, 2 critical);
    // the string spellings stay as a fallback for the clients that
    // shipped one, but a spec-compliant send must not read as Normal
    let byte = hints
        .get("urgency")
        .and_then(|value| value.downcast_ref::<u8>().ok())
        .map(|byte| match byte {
            2 => Urgency::Critical,
            1 => Urgency::Normal,
            _ => Urgency::Low,
        });
    let text = hints
        .get("urgency")
        .and_then(|value| <&Str>::try_from(value).ok())
        .map(|urgency| match urgency.as_str() {
            "critical" => Urgency::Critical,
            "normal" => Urgency::Normal,
            _ => Urgency::Low,
        });
    byte.or(text).unwrap_or(Urgency::Normal)
}

/// The expire hint → how long the toast hangs: -1 = our default, 0 = the
/// cap; anything longer than the cap clamps to it (a toast banner is a
/// tap on the shoulder, not a wallpaper).
pub fn toast_duration(expire_timeout: i32) -> Duration {
    match expire_timeout {
        -1 => DEFAULT_EXPIRE,
        0 => MAX_EXPIRE,
        ms if ms > 0 => Duration::from_millis(ms as u64).min(MAX_EXPIRE),
        _ => DEFAULT_EXPIRE,
    }
}

/// The whole state of the notification center, on the main thread.
pub struct NotificationState {
    /// Newest first, capped at `MAX_HISTORY`.
    pub notifications: Vec<Notification>,
    /// Which history entries still need the person: drives the bell.
    attention: Attention,
    /// The shell's own asks whose toast opens a panel when tapped.
    opens: HashMap<u32, crate::panel::PanelKind>,
    /// Mirrored from Settings (the source of truth; persisted there).
    pub dnd: bool,
    /// Whether the quiet-hours window is active right now (recomputed
    /// on a slow tick and on settings changes).
    pub scheduled: bool,
    /// A manual toggle's decision inside an active window: it holds
    /// until the window boundary re-arms the schedule.
    manual_override: Option<bool>,
    settings: Entity<Settings>,
    signals: Sender<SignalOut>,
    /// The toast currently on screen, if any: its notification id and window.
    toast: Option<(
        u32,
        gpui::WindowHandle<crate::notifications_view::ToastView>,
    )>,
    /// Notifications waiting to toast, oldest first: a burst shows as
    /// one toast after another instead of the newest clobbering the
    /// rest before they were seen. Bounded at `TOAST_QUEUE_CAP`.
    toast_queue: VecDeque<u32>,
    /// Open prompts and urgent toasts that are off stage, first to
    /// return first: ones that stepped aside for another toast, or
    /// wait for the panel to close, and prompts that wait behind
    /// another toast or are held by DND. They show once the queue is
    /// empty. Only history entries are ever in here, so `MAX_HISTORY`
    /// bounds it.
    held: VecDeque<u32>,
    /// Open notification panels. The list shows what arrives, so
    /// nothing pops up over it. A count, because a closed panel's view
    /// can be released after the next one opens.
    panels: usize,
    /// Ids the shell mints for its own notifications. Offset far past
    /// the daemon's counter so a self-push can never replace a client's
    /// toast by id collision.
    next_id: AtomicU32,
}

impl NotificationState {
    fn new(settings: Entity<Settings>, signals: Sender<SignalOut>, cx: &mut Context<Self>) -> Self {
        let dnd = settings.read(cx).notifications.dnd;
        let scheduled = {
            let s = settings.read(cx).notifications;
            match (s.quiet_from, s.quiet_to) {
                (Some(from), Some(to)) => crate::settings::in_quiet_window(now_minutes(), from, to),
                _ => false,
            }
        };
        cx.observe(&settings, |this, _, cx| this.on_settings(cx))
            .detach();
        Self {
            notifications: Vec::new(),
            attention: Attention::default(),
            opens: HashMap::new(),
            dnd,
            scheduled,
            manual_override: None,
            settings,
            signals,
            toast: None,
            toast_queue: VecDeque::new(),
            held: VecDeque::new(),
            panels: 0,
            next_id: AtomicU32::new(1_000_000),
        }
    }

    /// Settings moved: re-mirror the manual DND value and re-read the
    /// quiet window (an edit may have crossed a boundary).
    fn on_settings(&mut self, cx: &mut Context<Self>) {
        let dnd = self.settings.read(cx).notifications.dnd;
        if self.dnd != dnd {
            self.dnd = dnd;
        }
        self.evaluate_schedule(cx);
        // DND may have just ended, by the toggle or by an edit
        self.fill_stage(cx);
    }

    /// The DND state that actually gates toasts: inside the quiet
    /// window it is on unless the manual override says otherwise;
    /// outside, it is the plain mirrored toggle.
    pub fn dnd_effective(&self) -> bool {
        if self.scheduled {
            self.manual_override.unwrap_or(true)
        } else {
            self.dnd
        }
    }

    /// Re-read the quiet-hours window from settings; a boundary
    /// crossing flips `scheduled` and clears any manual override (the
    /// override's contract is to hold until the next boundary).
    fn evaluate_schedule(&mut self, cx: &mut Context<Self>) {
        let scheduled = {
            let s = self.settings.read(cx).notifications;
            match (s.quiet_from, s.quiet_to) {
                (Some(from), Some(to)) => crate::settings::in_quiet_window(now_minutes(), from, to),
                _ => false,
            }
        };
        if scheduled != self.scheduled {
            self.scheduled = scheduled;
            self.manual_override = None;
            log::info!("quiet hours {}", if scheduled { "on" } else { "off" });
            cx.notify();
            self.fill_stage(cx);
        }
    }

    /// Whether a notification with this urgency may show its toast:
    /// DND silences everything except a critical allowed through by
    /// the quiet-hours pass-through.
    fn toast_allowed(&self, urgency: Urgency, cx: &Context<Self>) -> bool {
        if !self.dnd_effective() {
            return true;
        }
        let settings = self.settings.read(cx);
        settings.notifications.quiet_urgent && urgency == Urgency::Critical
    }

    /// The shell notifying itself: the signer's "asks waiting" nudge and
    /// a failed act's sentence ride the same road a client's Notify call
    /// would: DND, history, and the toast behave identically.
    /// Returns the id it was given.
    pub fn push(&mut self, notification: Notification, cx: &mut Context<Self>) -> u32 {
        self.post(None, notification, cx)
    }

    /// Post the shell's own notification under `id`, replacing the
    /// entry already there, or under a new id when None. Returns the
    /// id, for the source to revise or withdraw it later.
    pub fn post(
        &mut self,
        id: Option<u32>,
        mut notification: Notification,
        cx: &mut Context<Self>,
    ) -> u32 {
        notification.id = id.unwrap_or_else(|| self.next_id.fetch_add(1, Ordering::Relaxed));
        self.attention.waiting.remove(&notification.id);
        self.opens.remove(&notification.id);
        self.land(notification, cx)
    }

    /// The shell's own ask, such as the signer's waiting asks: a post
    /// that stays on the bell until its source withdraws it or the
    /// person dismisses it (opening the panel does not clear it), and
    /// whose toast opens `panel` when tapped.
    pub fn post_ask(
        &mut self,
        id: Option<u32>,
        mut notification: Notification,
        panel: crate::panel::PanelKind,
        cx: &mut Context<Self>,
    ) -> u32 {
        if !notification.actions.iter().any(|(key, _)| key == "default") {
            notification.actions.push(("default".into(), "Open".into()));
        }
        let id = self.post(id, notification, cx);
        self.attention.waiting.insert(id);
        self.opens.insert(id, panel);
        cx.notify();
        id
    }

    /// New text for the shell's own notification, in place: no new
    /// toast, and it counts on the bell as it did before.
    pub fn revise(&mut self, id: u32, body: String, cx: &mut Context<Self>) {
        if let Some(notification) = self.notifications.iter_mut().find(|n| n.id == id)
            && notification.body != body
        {
            notification.body = body;
            cx.notify();
        }
    }

    /// The source settled what its notification was about: it leaves
    /// the history and the bell.
    pub fn withdraw(&mut self, id: u32, cx: &mut Context<Self>) {
        self.dismiss(id, 3, cx);
    }

    /// The count the bell shows: history entries that still need the
    /// person.
    pub fn unread(&self) -> usize {
        self.attention.count(&self.notifications)
    }

    /// Put a new or replacing notification in the history and on its
    /// way to a toast. A replacement keeps its id and its one place on
    /// the bell.
    fn land(&mut self, notification: Notification, cx: &mut Context<Self>) -> u32 {
        let id = notification.id;
        let urgency = notification.urgency;
        let previous = self
            .notifications
            .iter()
            .find(|existing| existing.id == id)
            .cloned();
        self.notifications.retain(|existing| existing.id != id);
        for evicted in insert_notification(&mut self.notifications, notification, MAX_HISTORY) {
            self.retire_evicted(evicted, cx);
        }
        if let Some(previous) = previous {
            self.drop_images(&previous, cx);
        }
        self.attention.arrived(id, self.panels > 0);
        cx.notify();
        self.stage(id, urgency, cx);
        id
    }

    /// A new or replaced notification's way to its toast. DND keeps it
    /// to the history, except that a prompt is also held for when DND
    /// ends: silence is not an answer. An open panel does the same,
    /// and holds an urgent one that DND would let show too.
    fn stage(&mut self, id: u32, urgency: Urgency, cx: &mut Context<Self>) {
        // a replacement may have stopped being a prompt
        self.held.retain(|&held| held != id);
        let allowed = self.toast_allowed(urgency, cx);
        if allowed && self.panels == 0 {
            self.show_toast(id, cx);
            return;
        }
        // what it replaced must not stay up: a prompt's toast has no
        // clock to take its old text and buttons down
        self.close_toast_if(id, cx);
        self.toast_queue.retain(|&queued| queued != id);
        if self.is_prompt(id) || (allowed && self.stays(id)) {
            hold(&mut self.held, id, false);
        }
    }

    fn stays(&self, id: u32) -> bool {
        self.notifications.iter().any(|n| n.id == id && n.stays())
    }

    fn is_urgent(&self, id: u32) -> bool {
        self.notifications
            .iter()
            .any(|n| n.id == id && n.urgency == Urgency::Critical && n.stays())
    }

    fn is_prompt(&self, id: u32) -> bool {
        self.notifications
            .iter()
            .any(|n| n.id == id && n.is_prompt())
    }

    fn apply(&mut self, event: DaemonEvent, cx: &mut Context<Self>) {
        match event {
            DaemonEvent::Notify(notification) => {
                // a replace removes the old entry and keeps the id
                self.land(notification, cx);
            }
            DaemonEvent::CloseRequested(id) => self.dismiss(id, 3, cx),
        }
    }

    /// Remove a notification and emit Closed once: from the panel, the
    /// toast, or a client's CloseNotification call. Removal always happens;
    /// the closed flag only gates the dbus signal (an expired notification
    /// already signaled; it must still be dismissable from the history).
    pub fn dismiss(&mut self, id: u32, reason: u32, cx: &mut Context<Self>) {
        let Some(index) = self.notifications.iter().position(|n| n.id == id) else {
            return;
        };
        let already_closed = self.notifications[index].closed;
        let removed = self.notifications.remove(index);
        self.attention.forget(id);
        self.opens.remove(&id);
        // a queued toast whose notification is gone must never show
        self.toast_queue.retain(|&queued| queued != id);
        self.held.retain(|&held| held != id);
        cx.notify();
        if !already_closed {
            let _ = self.signals.try_send(SignalOut::Closed(id, reason));
        }
        // the entry is gone from everywhere that matters (the toast for
        // it closes just below), so its atlas tiles can go too
        self.drop_images(&removed, cx);
        self.close_toast_if(id, cx);
    }

    /// Invoke one of the notification's actions, then close it. The
    /// entry reads as closed first: the Action signal's own
    /// NotificationClosed covers it, and dismiss must not send a
    /// second Closed for the same id (clients saw one dismissal, a
    /// second is a protocol lie).
    pub fn invoke(&mut self, id: u32, action_key: String, cx: &mut Context<Self>) {
        if let Some(notification) = self
            .notifications
            .iter_mut()
            .find(|n| n.id == id && !n.closed)
        {
            notification.closed = true;
        }
        let opens = (action_key == "default")
            .then(|| self.opens.get(&id).copied())
            .flatten();
        let _ = self.signals.try_send(SignalOut::Action(id, action_key));
        self.dismiss(id, 2, cx);
        // the shell's own ask: its tap opens the panel that answers it,
        // once this update is done with the toast
        if let Some(kind) = opens {
            cx.defer(move |cx| {
                if !crate::panel::is_open(&kind, cx) {
                    crate::panel::toggle_panel(kind, cx);
                }
            });
        }
    }

    /// A click on the toast's body, with no default action to fire: a
    /// plain toast is dismissed. A prompt only leaves the screen, since
    /// a dismissal answers nothing: it stays open in the history, with
    /// its buttons, and does not come back by itself.
    pub fn put_away(&mut self, id: u32, cx: &mut Context<Self>) {
        if self.is_prompt(id) {
            self.close_toast_if(id, cx);
        } else {
            self.dismiss(id, 2, cx);
        }
    }

    /// The toast's own clock ran out (possibly paused and resumed along the
    /// way): signal Closed(1) once, close the toast, keep the history entry.
    pub fn expire_toast(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some(notification) = self.notifications.iter_mut().find(|n| n.id == id)
            && !notification.closed
        {
            notification.closed = true;
            let _ = self.signals.try_send(SignalOut::Closed(id, 1));
        }
        self.close_toast_if(id, cx);
    }

    /// DND rides Settings: the toggle flips it there, this mirrors it.
    /// Inside the quiet window the flip is an override (held until the
    /// boundary re-arms the schedule), not a write to the persisted
    /// manual value.
    pub fn toggle_dnd(&mut self, cx: &mut Context<Self>) {
        let dnd = !self.dnd_effective();
        if self.scheduled {
            self.manual_override = Some(dnd);
            cx.notify();
            self.fill_stage(cx);
        } else {
            self.settings
                .update(cx, |settings, cx| settings.set_notifications_dnd(dnd, cx));
        }
    }

    /// The panel opened: everything is seen, and nothing pops up until
    /// it closes. A toast that stays comes back then. The others are
    /// in the list, and their clients hear nothing yet, as under DND.
    pub fn panel_opened(&mut self, cx: &mut Context<Self>) {
        self.panels += 1;
        self.toast_queue.retain(|&queued| {
            let stays = self
                .notifications
                .iter()
                .any(|n| n.id == queued && n.stays());
            if stays {
                hold(&mut self.held, queued, false);
            }
            false
        });
        if let Some(id) = self.toast.as_ref().map(|(id, _)| *id) {
            if self.stays(id) {
                hold(&mut self.held, id, true);
            }
            self.close_toast(cx);
        }
        self.attention.seen_all();
        cx.notify();
    }

    pub fn panel_closed(&mut self, cx: &mut Context<Self>) {
        self.panels = self.panels.saturating_sub(1);
        self.fill_stage(cx);
    }

    /// Drop the whole history (the panel's clear button). Every cleared
    /// entry signals Closed: a client waiting on its notification is
    /// told the user dismissed it (reason 2), the same as a single
    /// dismissal, instead of hanging on a signal that never comes.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if !self.notifications.is_empty() {
            for notification in std::mem::take(&mut self.notifications) {
                if !notification.closed {
                    let _ = self.signals.try_send(SignalOut::Closed(notification.id, 2));
                }
                self.drop_images(&notification, cx);
            }
            self.toast_queue.clear();
            self.held.clear();
            self.close_toast(cx);
            self.attention = Attention::default();
            self.opens.clear();
            cx.notify();
        }
    }

    fn show_toast(&mut self, id: u32, cx: &mut Context<Self>) {
        match self.toast.as_ref().map(|(visible, _)| *visible) {
            // the client replaced its notification: restart the toast
            // with the fresh body (no expiry of anything)
            Some(visible) if visible == id => {
                self.close_toast(cx);
                self.open_toast(id, cx);
            }
            // a prompt that is not urgent never takes the stage from
            // anything: it waits its turn, and has no clock to miss
            // it by
            Some(_) if self.is_prompt(id) && !self.is_urgent(id) => {
                self.toast_queue.retain(|&queued| queued != id);
                hold(&mut self.held, id, false);
            }
            // one that stays is up: it steps aside, since it has no
            // clock to make room by, and comes back first. Under the
            // pointer it stays: buttons must not change beneath a
            // click. The newcomer queues until the pointer leaves
            // (`make_way`).
            Some(visible) if self.stays(visible) && !self.toast_hovered(cx) => {
                hold(&mut self.held, visible, true);
                self.close_toast(cx);
                self.open_toast(id, cx);
            }
            // urgent: next in line, and a full line never drops it
            Some(_) if self.is_urgent(id) => {
                self.toast_queue.retain(|&queued| queued != id);
                self.toast_queue.push_front(id);
            }
            // something else is on screen: queue, don't clobber. The
            // visible toast runs its own clock out (or the user deals
            // with it), then the queue takes the stage.
            Some(_) => {
                let notifications = &self.notifications;
                let keep = |id: u32| notifications.iter().any(|n| n.id == id && n.stays());
                if let Some(evicted) =
                    enqueue_capped(&mut self.toast_queue, id, TOAST_QUEUE_CAP, keep)
                {
                    self.retire_queued(evicted, cx);
                }
                cx.notify();
            }
            None => self.open_toast(id, cx),
        }
        // the toast's own ticker owns the clock (pauses while hovered) and
        // expires it; see ToastView::start_ticker
    }

    /// Open the toast window for one notification. The caller checked
    /// that it should be on stage.
    fn open_toast(&mut self, id: u32, cx: &mut Context<Self>) {
        // nothing on a locked screen: when the compositor refused the
        // session lock, the lock is only a surface, and a toast would
        // show the message above it. It stays in the list for later.
        if crate::surfaces::locked(cx) {
            return;
        }
        let Some(notification) = self.notifications.iter().find(|n| n.id == id).cloned() else {
            return;
        };
        let duration = (!notification.stays()).then(|| toast_duration(notification.expire_timeout));
        // with no clock, it would keep whatever waits behind it
        // waiting, so after a toast's usual time it steps aside
        if duration.is_none() && !self.toast_queue.is_empty() {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(DEFAULT_EXPIRE).await;
                let _ = this.update(cx, |this, cx| this.make_way(id, cx));
            })
            .detach();
        }
        let state = cx.entity();
        // toasts hang just off the bar's inner face, whichever edge
        // the bar hangs from
        let (position, edge) = cx
            .try_global::<crate::panel::PanelHost>()
            .map(|host| {
                let bar = host.toast_bar(cx);
                (bar.position, bar.bar_edge)
            })
            .unwrap_or((crate::settings::BarPosition::default(), 0.));
        match cx.open_window_sync(
            crate::notifications_view::toast_window_options(edge + 8., position),
            |_, cx| {
                cx.new(|cx| {
                    let view = crate::notifications_view::ToastView {
                        state: state.clone(),
                        notification: notification.clone(),
                        duration,
                        started_at: Instant::now(),
                        paused_at: None,
                        paused_total: Duration::ZERO,
                        height: crate::notifications_view::TOAST_HEIGHT,
                        resize_tries: 0,
                        measured: false,
                    };
                    // one that stays has no clock, so nothing to tick for
                    if duration.is_some() {
                        crate::notifications_view::ToastView::start_ticker(cx);
                    }
                    view
                })
            },
        ) {
            Ok(handle) => self.toast = Some((id, handle)),
            Err(err) => log::error!("failed to open toast window: {err:#}"),
        }
    }

    /// The stage emptied: show the next queued notification, skipping
    /// any that left the history while waiting, and re-checking the
    /// DND gate (quiet hours may have started while it waited).
    fn advance_toast(&mut self, cx: &mut Context<Self>) {
        if self.panels > 0 {
            return;
        }
        while let Some(next) = self.toast_queue.pop_front() {
            let urgency = self
                .notifications
                .iter()
                .find(|n| n.id == next)
                .map(|n| n.urgency);
            match urgency {
                None => continue,
                Some(urgency) if self.toast_allowed(urgency, cx) => {
                    self.open_toast(next, cx);
                    return;
                }
                Some(_) => self.retire_queued(next, cx),
            }
        }
        // nothing is passing through: the first one held that DND lets
        // show takes the stage, and the others keep waiting
        let next = self.held.iter().copied().find(|&held| {
            self.notifications
                .iter()
                .any(|n| n.id == held && n.stays() && self.toast_allowed(n.urgency, cx))
        });
        if let Some(next) = next {
            self.held.retain(|&held| held != next);
            self.open_toast(next, cx);
        }
    }

    /// DND may have let go of a held prompt: show it if nothing is up.
    fn fill_stage(&mut self, cx: &mut Context<Self>) {
        if self.toast.is_none() {
            self.advance_toast(cx);
        }
    }

    fn toast_hovered(&self, cx: &Context<Self>) -> bool {
        self.toast
            .as_ref()
            .is_some_and(|(_, handle)| handle.read(cx).is_ok_and(|view| view.paused_at.is_some()))
    }

    /// A toast that stays steps aside for whatever queued behind it:
    /// when its turn is up, or when the pointer that held it in place
    /// leaves.
    pub fn make_way(&mut self, id: u32, cx: &mut Context<Self>) {
        let visible = self.toast.as_ref().is_some_and(|(toast, _)| *toast == id);
        if visible && !self.toast_queue.is_empty() && self.stays(id) && !self.toast_hovered(cx) {
            hold(&mut self.held, id, true);
            self.close_toast(cx);
            self.advance_toast(cx);
        }
    }

    /// A queued notification that will never show (the queue
    /// overflowed): off the queue, and its client hears reason 1, the
    /// expiry shape, rather than hanging on a signal that never comes.
    fn retire_queued(&mut self, id: u32, _cx: &mut Context<Self>) {
        if let Some(notification) = self
            .notifications
            .iter_mut()
            .find(|n| n.id == id && !n.closed)
        {
            notification.closed = true;
            let _ = self.signals.try_send(SignalOut::Closed(id, 1));
        }
    }

    /// A history entry the cap pushed out before its toast showed:
    /// its icon's atlas tiles go, and its client hears Closed(1) the
    /// same as a queued eviction.
    fn retire_evicted(&mut self, evicted: Notification, cx: &mut Context<Self>) {
        self.attention.forget(evicted.id);
        self.opens.remove(&evicted.id);
        self.toast_queue.retain(|&queued| queued != evicted.id);
        self.held.retain(|&held| held != evicted.id);
        self.drop_images(&evicted, cx);
        if !evicted.closed {
            let _ = self.signals.try_send(SignalOut::Closed(evicted.id, 1));
        }
        // a prompt's toast has no clock to take it down
        self.close_toast_if(evicted.id, cx);
    }

    /// Close whatever toast is on screen.
    fn close_toast(&mut self, cx: &mut Context<Self>) {
        if let Some((_, handle)) = self.toast.take() {
            crate::panel::defer_close(
                Box::new(move |cx| {
                    if let Err(err) = handle.update(cx, |_, window, _| window.remove_window()) {
                        log::error!("closing toast failed: {err:#}");
                    }
                }),
                cx,
            );
        }
    }

    /// Free the atlas tiles of an entry that left the history. The `img`
    /// element never drops the tile it paints, so its images would
    /// otherwise pin their slots in the polychrome atlas forever: the
    /// atlas grows a new page once full, and on a real session those
    /// pages are what the suspend cycle swaps out.
    fn drop_images(&self, gone: &Notification, cx: &mut Context<Self>) {
        for image in unused_images(gone, &self.notifications) {
            cx.drop_image(image, None);
        }
    }

    /// Close the toast if it's showing this notification, and if it
    /// was, bring the next queued one on stage.
    fn close_toast_if(&mut self, id: u32, cx: &mut Context<Self>) {
        let was_visible = self
            .toast
            .as_ref()
            .is_some_and(|(toast_id, _)| *toast_id == id);
        if was_visible {
            self.close_toast(cx);
            self.advance_toast(cx);
        }
    }
}

/// What the bell counts (#199): each history entry's own "needs you"
/// state, so a replacement counts once and a dismissal removes only
/// what it counted. Prompts count for as long as they wait on an
/// answer, whatever this says.
#[derive(Debug, Default)]
struct Attention {
    /// Arrived while no panel was open, and not looked at since.
    unseen: HashSet<u32>,
    /// The shell's own asks: they count until their source withdraws
    /// them or the person dismisses them, panel or not.
    waiting: HashSet<u32>,
}

impl Attention {
    /// A new or replacing entry: unseen, unless a panel shows it as it
    /// lands.
    fn arrived(&mut self, id: u32, panel_open: bool) {
        if panel_open {
            self.unseen.remove(&id);
        } else {
            self.unseen.insert(id);
        }
    }

    /// The panel opened: everything ordinary is seen.
    fn seen_all(&mut self) {
        self.unseen.clear();
    }

    /// The entry left the history.
    fn forget(&mut self, id: u32) {
        self.unseen.remove(&id);
        self.waiting.remove(&id);
    }

    fn count(&self, list: &[Notification]) -> usize {
        list.iter()
            .filter(|n| {
                self.unseen.contains(&n.id) || self.waiting.contains(&n.id) || n.is_prompt()
            })
            .count()
    }
}

/// Newest first, capped: pure list surgery, testable without a context.
/// Returns the entries the cap pushed out, whose icons the caller must
/// drop from the atlas.
fn insert_notification(
    list: &mut Vec<Notification>,
    notification: Notification,
    cap: usize,
) -> Vec<Notification> {
    list.insert(0, notification);
    if list.len() > cap {
        return list.split_off(cap);
    }
    Vec::new()
}

/// Queue one id, bounded: a repeat id is a no-op (a replaced
/// notification keeps its queue slot), and overflowing the cap evicts
/// the oldest waiting that `keep` does not protect, returned for the
/// caller to retire.
fn enqueue_capped(
    queue: &mut VecDeque<u32>,
    id: u32,
    cap: usize,
    keep: impl Fn(u32) -> bool,
) -> Option<u32> {
    if !queue.contains(&id) {
        queue.push_back(id);
    }
    if queue.len() <= cap {
        return None;
    }
    let oldest = queue.iter().position(|&queued| !keep(queued))?;
    queue.remove(oldest)
}

/// Hold a toast off stage, once: behind the others, or ahead of them
/// when it was already showing and only stepped aside.
fn hold(line: &mut VecDeque<u32>, id: u32, first: bool) {
    line.retain(|&held| held != id);
    if first {
        line.push_front(id);
    } else {
        line.push_back(id);
    }
}

/// The images of an entry that left the list which nothing in it still
/// shows: an app's notifications share its icon, and a toast that is not
/// redrawing would keep painting the freed tile.
fn unused_images(gone: &Notification, list: &[Notification]) -> Vec<Arc<gpui::RenderImage>> {
    fn rasters(notification: &Notification) -> impl Iterator<Item = &Arc<gpui::RenderImage>> {
        [&notification.icon, &notification.picture]
            .into_iter()
            .filter_map(|image| match image {
                Some(IconImage::Raster(image)) => Some(image),
                _ => None,
            })
    }
    rasters(gone)
        .filter(|image| {
            !list
                .iter()
                .flat_map(rasters)
                .any(|shown| Arc::ptr_eq(shown, image))
        })
        .cloned()
        .collect()
}

/// "now", "3m", "2h", "1d" (the list's timestamps).
pub fn time_ago(received_at: Timestamp) -> String {
    let minutes = Timestamp::now().duration_since(received_at).as_mins();
    if minutes < 1 {
        "now".to_string()
    } else if minutes < 60 {
        format!("{minutes}m")
    } else if minutes < 60 * 24 {
        format!("{}h", minutes / 60)
    } else {
        format!("{}d", minutes / (60 * 24))
    }
}

/// Minutes since local midnight: the quiet-hours check's "now".
fn now_minutes() -> u32 {
    let now = crate::clock::now();
    now.hour() as u32 * 60 + now.minute() as u32
}

/// Start the daemon and hand back the state it feeds. The daemon runs on the
/// background executor; events ride a channel into the app's loop (the
/// same shape as the niri stream); signal emission rides one back.
pub fn start(settings: Entity<Settings>, cx: &mut App) -> Entity<NotificationState> {
    let (events_tx, events_rx) = unbounded();
    let (signals_tx, signals_rx) = unbounded();

    let state = cx.new(|cx| NotificationState::new(settings, signals_tx, cx));

    cx.background_spawn(async move {
        if let Err(err) = run_daemon(events_tx, signals_rx).await {
            log::error!("notification daemon terminated: {err:#}");
        }
    })
    .detach();

    let event_state = state.clone();
    cx.spawn(async move |cx| {
        while let Ok(event) = events_rx.recv().await {
            event_state.update(cx, |state, cx| state.apply(event, cx));
        }
    })
    .detach();

    // the quiet-hours clock: a slow tick re-evaluates the window, so a
    // boundary crossing needs no other excuse to flip the schedule.
    // The weak handle is the exit: when the entity is released, the
    // tick stops, the session's other loops' shape.
    let tick_state = state.downgrade();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_secs(30))
                .await;
            if tick_state
                .update(cx, |state, cx| state.evaluate_schedule(cx))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();

    state
}

async fn run_daemon(
    events: Sender<DaemonEvent>,
    signals: Receiver<SignalOut>,
) -> anyhow::Result<()> {
    // one daemon per bus: if another owns the name, claiming fails loudly
    let daemon = KumaDaemon {
        events,
        next_id: AtomicU32::new(0),
    };
    let connection = zbus::connection::Builder::session()?
        .name("org.freedesktop.Notifications")?
        .serve_at(OBJECT_PATH, daemon)?
        .build()
        .await?;
    let emitter = SignalEmitter::new(&connection, OBJECT_PATH)?;
    log::info!("notification daemon online at {OBJECT_PATH}");

    while let Ok(signal) = signals.recv().await {
        match signal {
            SignalOut::Closed(id, reason) => {
                KumaDaemon::notification_closed(&emitter, id, reason).await?;
            }
            SignalOut::Action(id, action_key) => {
                KumaDaemon::action_invoked(&emitter, id, action_key.clone()).await?;
                KumaDaemon::notification_closed(&emitter, id, 2).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_huge_notification_is_cut_to_size() {
        let body = "é".repeat(BODY_MAX);
        let cut = clip(body, BODY_MAX);
        assert!(cut.len() <= BODY_MAX);
        assert!(cut.ends_with('…'));
        assert_eq!(clip("short".into(), BODY_MAX), "short");
    }
    use zbus::zvariant::Str;

    fn notification(id: u32) -> Notification {
        Notification {
            id,
            app_name: "test".into(),
            icon: None,
            picture: None,
            summary: "summary".into(),
            body: String::new(),
            actions: Vec::new(),
            urgency: Urgency::Normal,
            received_at: Timestamp::now(),
            expire_timeout: -1,
            closed: false,
        }
    }

    fn prompt(id: u32) -> Notification {
        Notification {
            actions: vec![("allow".into(), "Allow".into())],
            expire_timeout: 0,
            ..notification(id)
        }
    }

    #[test]
    fn a_replacement_counts_once() {
        let list = vec![notification(1)];
        let mut attention = Attention::default();
        attention.arrived(1, false);
        // the client replaced it, keeping the id
        attention.arrived(1, false);
        assert_eq!(attention.count(&list), 1);
    }

    #[test]
    fn dismissing_a_seen_entry_leaves_the_unseen_counted() {
        let mut list = vec![notification(2), notification(1)];
        let mut attention = Attention::default();
        attention.arrived(1, false);
        attention.seen_all();
        attention.arrived(2, false);
        // the seen one goes: the new one still counts
        list.retain(|n| n.id != 1);
        attention.forget(1);
        assert_eq!(attention.count(&list), 1);
    }

    #[test]
    fn opening_the_panel_leaves_prompts_and_asks_counted() {
        let list = vec![notification(3), prompt(2), notification(1)];
        let mut attention = Attention::default();
        for id in [1, 2, 3] {
            attention.arrived(id, false);
        }
        attention.waiting.insert(3);
        assert_eq!(attention.count(&list), 3);
        attention.seen_all();
        assert_eq!(
            attention.count(&list),
            2,
            "the prompt and the shell's ask still wait"
        );
        // arriving while a panel shows it is seen at once
        attention.arrived(1, true);
        assert_eq!(attention.count(&list), 2);
    }

    #[test]
    fn a_withdrawn_ask_leaves_the_bell() {
        let mut list = vec![notification(7)];
        let mut attention = Attention::default();
        attention.arrived(7, false);
        attention.waiting.insert(7);
        attention.seen_all();
        assert_eq!(attention.count(&list), 1);
        list.clear();
        attention.forget(7);
        assert_eq!(attention.count(&list), 0);
        assert!(attention.unseen.is_empty() && attention.waiting.is_empty());
    }

    #[test]
    fn an_answered_prompt_stops_counting() {
        let mut answered = prompt(4);
        answered.closed = true;
        let attention = Attention::default();
        assert_eq!(attention.count(&[prompt(5), answered]), 1);
    }

    #[test]
    fn actions_pairs_survive_odd_lists() {
        let flat = [
            "default".to_string(),
            "Default".to_string(),
            "key".to_string(),
        ];
        assert_eq!(
            parse_actions(&flat),
            vec![("default".to_string(), "Default".to_string())]
        );
        assert!(parse_actions(&[]).is_empty());
    }

    #[test]
    fn urgency_hint_maps_to_levels() {
        let mut hints = HashMap::new();
        // the spec's wire form: a byte
        hints.insert("urgency".to_string(), OwnedValue::from(2u8));
        assert_eq!(urgency_from_hints(&hints), Urgency::Critical);
        hints.insert("urgency".to_string(), OwnedValue::from(1u8));
        assert_eq!(urgency_from_hints(&hints), Urgency::Normal);
        hints.insert("urgency".to_string(), OwnedValue::from(0u8));
        assert_eq!(urgency_from_hints(&hints), Urgency::Low);

        // legacy string spellings still map
        hints.insert(
            "urgency".to_string(),
            OwnedValue::from(Str::from("critical")),
        );
        assert_eq!(urgency_from_hints(&hints), Urgency::Critical);

        hints.insert("urgency".to_string(), OwnedValue::from(Str::from("normal")));
        assert_eq!(urgency_from_hints(&hints), Urgency::Normal);

        // missing hints default to normal
        hints.remove("urgency");
        assert_eq!(urgency_from_hints(&hints), Urgency::Normal);
    }

    #[test]
    fn toast_duration_honors_client_hints_with_a_cap() {
        assert_eq!(toast_duration(-1), DEFAULT_EXPIRE);
        assert_eq!(toast_duration(0), MAX_EXPIRE);
        assert_eq!(toast_duration(2000), Duration::from_secs(2));
        // absurd and never-expiring hints clamp to the cap
        assert_eq!(toast_duration(600_000), MAX_EXPIRE);
    }

    #[test]
    fn history_is_newest_first_and_capped() {
        let mut list = Vec::new();
        let mut evicted_all = Vec::new();
        for id in 1..=60 {
            evicted_all.extend(insert_notification(&mut list, notification(id), 50));
        }
        // newest first, and the 50 newest survived
        assert_eq!(list.len(), 50);
        assert_eq!(list[0].id, 60);
        assert_eq!(list.last().unwrap().id, 11);
        // the 10 oldest were pushed out, oldest first: their icons are
        // what the caller must drop from the atlas
        let mut evicted_ids: Vec<u32> = evicted_all.iter().map(|n| n.id).collect();
        evicted_ids.sort_unstable();
        assert_eq!(evicted_ids, (1..=10).collect::<Vec<u32>>());
        // at the cap, insertion pushes out exactly the oldest
        let evicted = insert_notification(&mut list, notification(61), 50);
        assert_eq!(evicted.iter().map(|n| n.id).collect::<Vec<u32>>(), [11]);
        assert_eq!(list[0].id, 61);
        assert_eq!(list.len(), 50);
    }

    #[test]
    fn the_toast_queue_is_fifo_bounded_and_repeat_safe() {
        let mut queue = VecDeque::new();
        // fifo, bounded: the cap holds and overflow evicts the oldest
        for id in 1..=4u32 {
            assert_eq!(
                enqueue_capped(&mut queue, id, 3, |_| false),
                if id == 4 { Some(1) } else { None },
                "the fourth enqueue evicts the first"
            );
        }
        assert_eq!(queue.make_contiguous(), &[2, 3, 4]);

        // a repeat id is a no-op: a replaced notification keeps its
        // place, nothing evicts
        assert_eq!(enqueue_capped(&mut queue, 3, 3, |_| false), None);
        assert_eq!(queue.make_contiguous(), &[2, 3, 4]);

        // a full line drops the oldest it may, never a protected one
        let urgent = |id: u32| id == 2;
        assert_eq!(enqueue_capped(&mut queue, 5, 3, urgent), Some(3));
        assert_eq!(queue.make_contiguous(), &[2, 4, 5]);
        assert_eq!(enqueue_capped(&mut queue, 6, 3, |_| true), None);
        assert_eq!(queue.make_contiguous(), &[2, 4, 5, 6]);
    }

    #[test]
    fn urgent_notifications_and_prompts_stay() {
        let mut urgent = notification(1);
        assert!(!urgent.stays());
        urgent.urgency = Urgency::Critical;
        assert!(urgent.stays() && !urgent.is_prompt());
        // a timeout the client asked for does not take it down
        urgent.expire_timeout = 2000;
        assert!(urgent.stays());
        urgent.closed = true;
        assert!(!urgent.stays());

        let mut prompt = notification(2);
        prompt.expire_timeout = 0;
        prompt.actions = vec![("accept".into(), "Accept".into())];
        assert!(prompt.stays());
    }

    #[test]
    fn only_a_lasting_question_is_a_prompt() {
        let ask = |expire_timeout: i32, keys: &[&str], closed: bool| Notification {
            id: 1,
            app_name: "blueman".into(),
            icon: None,
            picture: None,
            summary: "Bluetooth Authentication".into(),
            body: String::new(),
            actions: keys
                .iter()
                .map(|key| (key.to_string(), key.to_string()))
                .collect(),
            urgency: Urgency::Normal,
            received_at: Timestamp::now(),
            expire_timeout,
            closed,
        };
        // Blueman's AuthorizeService request
        assert!(ask(0, &["always", "accept", "deny"], false).is_prompt());
        // no buttons, or only the body's click: nothing to wait for
        assert!(!ask(0, &[], false).is_prompt());
        assert!(!ask(0, &["default"], false).is_prompt());
        assert!(ask(0, &["default", "reply"], false).is_prompt());
        // the client did not ask for it to stay
        assert!(!ask(-1, &["accept"], false).is_prompt());
        assert!(!ask(600_000, &["accept"], false).is_prompt());
        // its client already heard Closed: no answer is expected
        assert!(!ask(0, &["accept"], true).is_prompt());
    }

    #[test]
    fn held_prompts_keep_their_order_and_never_repeat() {
        let mut prompts = VecDeque::new();
        hold(&mut prompts, 1, false);
        hold(&mut prompts, 2, false);
        assert_eq!(prompts.make_contiguous(), &[1, 2]);
        // one that stepped aside comes back first
        hold(&mut prompts, 3, true);
        assert_eq!(prompts.make_contiguous(), &[3, 1, 2]);
        // holding it again moves it, never doubles it
        hold(&mut prompts, 1, true);
        assert_eq!(prompts.make_contiguous(), &[1, 3, 2]);
        hold(&mut prompts, 1, false);
        assert_eq!(prompts.make_contiguous(), &[3, 2, 1]);
    }

    #[test]
    fn an_image_is_freed_when_nothing_else_shows_it() {
        fn raster() -> Arc<gpui::RenderImage> {
            Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                image::Frame::new(image::RgbaImage::new(1, 1))
            ]))
        }
        let (icon, photo) = (raster(), raster());
        let mut gone = notification(1);
        assert!(unused_images(&gone, &[]).is_empty());
        gone.icon = Some(IconImage::Raster(icon.clone()));
        gone.picture = Some(IconImage::Raster(photo.clone()));
        let freed = |list: &[Notification]| {
            unused_images(&gone, list)
                .iter()
                .map(|image| image.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(freed(&[]), [icon.id, photo.id]);
        assert_eq!(freed(&[notification(2)]), [icon.id, photo.id]);
        // another one from the app, or the replacement: the icon stays
        let mut other = notification(2);
        other.icon = Some(IconImage::Raster(icon.clone()));
        other.picture = Some(IconImage::Raster(raster()));
        assert_eq!(freed(&[notification(3), other.clone()]), [photo.id]);
        // shown as either one
        other.picture = Some(IconImage::Raster(photo.clone()));
        assert!(freed(&[other]).is_empty());
    }

    #[test]
    fn time_ago_buckets() {
        let now = Timestamp::now();
        assert_eq!(time_ago(now), "now");
        assert_eq!(time_ago(now - jiff::SignedDuration::from_mins(3)), "3m");
        assert_eq!(time_ago(now - jiff::SignedDuration::from_hours(2)), "2h");
        assert_eq!(time_ago(now - jiff::SignedDuration::from_hours(24)), "1d");
    }
}

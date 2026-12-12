//! The polkit authentication agent: registers on the system bus as the
//! session's `org.freedesktop.PolicyKit1.AuthenticationAgent` and answers
//! polkitd's `BeginAuthentication` with a centered card (a password field,
//! an identity picker when the requested identities resolve to more than
//! one user, and a note line). This replaces the alien GTK agent
//! (mate-polkit) that answered prompts before; the OS image drops it once
//! this works.
//!
//! The PAM conversation rides polkit 127's helper, in the reference
//! agent's two modes: the socket-activated helper
//! (`/run/polkit/agent-helper.socket`) when it exists, else the setuid
//! spawn (`polkit-agent-helper-1`, username as argv, cookie on stdin).
//! kumaOS 45.9.0 ships the socket unit and no setuid bit, so there it is
//! the socket. In both modes the HELPER reports success to polkitd
//! itself and writes `SUCCESS` only after the authority accepted, so a
//! `SUCCESS` line means done and the method reply goes out at once. The
//! method is deliberately kept open across failed attempts: a wrong
//! password only ends the helper exchange, so the card stays up for
//! a retry until the user succeeds or dismisses it.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent, Render,
    SharedString, Task, Window, WindowHandle, WindowOptions, div,
    layer_shell::KeyboardInteractivity, prelude::*, px, rgb, rgba,
};
use kuma_platform::design::{
    RADIUS_CONTROL, RADIUS_INNER, RADIUS_SURFACE, SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XL, SPACE_XS,
    TEXT_BODY, TEXT_HEADING, TEXT_TITLE,
};
use smol::channel::{Receiver, Sender, bounded, unbounded};
use zbus::zvariant::{OwnedValue, Value};
use zeroize::Zeroize;

use crate::auth_ui::{self, icon};
use crate::fingerprint;
use crate::lock::{AuthNote, LockState};

const AUTHORITY_DEST: &str = "org.freedesktop.PolicyKit1";
const AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const AUTHORITY_IFACE: &str = "org.freedesktop.PolicyKit1.Authority";
const AGENT_PATH: &str = "/org/kuma/PolicyKit1/AuthenticationAgent";
/// polkit 127's socket-activated helper, preferred when the unit is up;
/// the setuid spawn fallback runs when it is not (kumaOS ships the socket,
/// distro installs often do not).
const HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";
/// A dead connection (system bus restart) retries rather than ending the
/// feature, night-light style.
const RETRY: Duration = Duration::from_secs(5);
/// How often the agent task checks whether its connection died.
const LIVENESS: Duration = Duration::from_secs(5);
const CARD_WIDTH: f32 = 400.;

/// Register and serve the agent for the shell's lifetime. Started from
/// main like the other singletons; holds the lock state so prompts refuse
/// to open under the lock screen.
pub fn run(lock: &Entity<LockState>, cx: &mut App) {
    let state = cx.new(|_| PolkitState {
        lock: lock.clone(),
        prompt: None,
        window: None,
        generation: 0,
    });

    let (tx, rx) = unbounded::<AgentEvent>();
    cx.background_spawn(async move {
        if let Err(err) = run_agent(tx).await {
            log::error!("polkit agent terminated: {err:#}");
        }
    })
    .detach();

    // an authentication prompt under the lock screen is pointless and
    // would fight the lock surfaces for the exclusive keyboard
    let lock_state = state.clone();
    cx.observe(lock, move |lock: Entity<LockState>, cx: &mut App| {
        if lock.read(cx).is_locked() {
            let _ = lock_state.update(cx, |state, cx| state.dismiss(cx));
        }
    })
    .detach();

    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            let _ = cx.update(|cx| match event {
                AgentEvent::Cancel { cookie } => {
                    state.update(cx, |state, cx| state.cancelled(&cookie, cx));
                }
                AgentEvent::Begin(request) => {
                    // the window opens outside any PolkitState update:
                    // opening paints the first frame, and the view's render
                    // reads the state (see open_lock_surfaces)
                    let wants_window = state.update(cx, |state, cx| state.begin(request, cx));
                    if wants_window {
                        let handle = cx.open_window(prompt_window_options(), |window, cx| {
                            cx.new(|cx| PromptView::new(state.clone(), window, cx))
                        });
                        let _ = state.update(cx, |state, _| state.window = handle.ok());
                    }
                }
            });
        }
    })
    .detach();
}

/// The request polkitd sent, parsed from the D-Bus call.
struct BeginPrompt {
    action_id: String,
    message: String,
    cookie: String,
    identities: Vec<Identity>,
    /// the reply path back into the awaiting D-Bus handler
    reply: Sender<Outcome>,
}

/// What the UI told the awaiting `BeginAuthentication` handler.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    /// authenticated and accepted by the authority
    Done,
    /// dismissed, refused, or unreachable: polkitd sees an error
    Dismissed,
}

enum AgentEvent {
    Begin(BeginPrompt),
    Cancel { cookie: String },
}

/// The one prompt state: the open card's content plus the reply path.
/// All key events from the surface feed into here.
struct Prompt {
    cookie: String,
    message: String,
    candidates: Vec<Candidate>,
    chosen: usize,
    /// the list of accounts is open
    choosing: bool,
    password: String,
    /// All of the password is selected (Ctrl+A): the next key replaces it.
    password_selected: bool,
    /// set while a helper exchange is in flight
    busy: bool,
    /// the in-flight exchange is a fingerprint attempt (empty field),
    /// not a password one: its failures read differently on the card
    finger: bool,
    /// the availability probe came back positive: the card opened the
    /// listener and the hint line says so
    finger_ready: bool,
    /// touch is over for this request, whichever account is chosen: an
    /// attempt failed in a way that trying again could repeat forever
    touch_stopped: bool,
    /// waits for the reader, to start a touch attempt
    touch_wait: Option<Task<()>>,
    /// the touch attempt reached PAM's password question, which waits
    /// for what is typed (#184)
    awaiting: bool,
    /// where the touch attempt takes that password from
    password_tx: Option<Sender<String>>,
    /// how to kill the in-flight exchange (socket shutdown, or the
    /// setuid child): a typed password supersedes the listener
    cancel: Option<HelperCancel>,
    /// cancel was asked before the worker handed the handle over
    cancel_requested: bool,
    /// the generation that was superseded mid-exchange: its end is
    /// silent, never an error card
    cancelled: Option<u64>,
    /// PAM's info/error text, our own status, or the failure line
    note: Option<AuthNote>,
    /// bumped on every resubmit so stale pump events drop
    generation: u64,
    /// set once the exchange ended, so a late note cannot overwrite the
    /// final status
    finished: Option<u64>,
    reply: Sender<Outcome>,
}

impl Prompt {
    /// Whether a password is being checked. The fingerprint listener is
    /// busy too, but leaves the field free for typing.
    fn checking(&self) -> bool {
        self.busy && !self.finger
    }

    /// Whether Enter has something to send: a password, or a touch.
    fn can_attempt(&self) -> bool {
        !self.password.is_empty() || self.finger_ready
    }

    /// The probe's answer, unless touch is over for this request.
    fn set_ready(&mut self, ready: bool) {
        self.finger_ready = ready && !self.touch_stopped;
    }

    fn stop_touch(&mut self) {
        self.touch_stopped = true;
        self.finger_ready = false;
        self.touch_wait = None;
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        // a dismissed or superseded prompt scrubs its typed password:
        // the lock screen and the vault form leave no heap copy behind,
        // and neither does this one
        self.password.zeroize();
        // and the fingerprint listener dies with the card: an exchange
        // left running would hold the reader (and the worker) for the
        // daemon's full no-touch timeout after the user moved on
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }
}

pub struct PolkitState {
    lock: Entity<LockState>,
    prompt: Option<Prompt>,
    window: Option<WindowHandle<PromptView>>,
    /// the last exchange's number. They are never reused, so a late end
    /// from one request cannot be taken for the next one's
    generation: u64,
}

impl PolkitState {
    /// Handle a `BeginAuthentication`. Returns true when the card should
    /// open (the caller opens it outside this update).
    fn begin(&mut self, request: BeginPrompt, cx: &mut Context<Self>) -> bool {
        if self.lock.read(cx).is_locked() {
            log::warn!(
                "polkit: refusing {}: the session is locked",
                request.action_id
            );
            let _ = request.reply.try_send(Outcome::Dismissed);
            return false;
        }
        // one prompt at a time: a second concurrent request is refused
        // (polkitd reports the failure to its own caller). A prompt whose
        // surface died with its output is cleared here instead, so a new
        // request can open fresh.
        if let Some(existing) = self.prompt.take() {
            if self.window_live(cx) {
                log::warn!(
                    "polkit: refusing {}: a prompt is already open",
                    request.action_id
                );
                let _ = existing.reply.try_send(Outcome::Dismissed);
                self.prompt = Some(existing);
                return false;
            }
            log::warn!("polkit: dropping a prompt whose surface is gone");
            let _ = existing.reply.try_send(Outcome::Dismissed);
        }
        let candidates = resolve_candidates(&request.identities, &passwd_text(), &group_text());
        if candidates.is_empty() {
            log::error!(
                "polkit: no candidate user for {} (identities: {:?})",
                request.action_id,
                request.identities
            );
            let _ = request.reply.try_send(Outcome::Dismissed);
            return false;
        }
        log::info!(
            "polkit: prompt for {}: {}",
            request.action_id,
            request.message
        );
        self.prompt = Some(Prompt {
            cookie: request.cookie,
            message: request.message,
            candidates,
            chosen: 0,
            choosing: false,
            password: String::new(),
            password_selected: false,
            busy: false,
            finger: false,
            finger_ready: false,
            touch_stopped: false,
            touch_wait: None,
            awaiting: false,
            password_tx: None,
            cancel: None,
            cancel_requested: false,
            cancelled: None,
            note: None,
            generation: 0,
            finished: None,
            reply: request.reply,
        });
        cx.notify();
        self.listen(cx);
        true
    }

    /// Start the fingerprint listener for the chosen account: a touch
    /// should be enough, no enter first (GNOME's convention). Started only
    /// when the hardware can carry one, probed off the UI thread.
    fn listen(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        prompt.finger_ready = false;
        prompt.touch_wait = None;
        if prompt.touch_stopped {
            return;
        }
        let cookie = prompt.cookie.clone();
        let user = prompt.candidates[prompt.chosen].name.clone();
        let probed = user.clone();
        cx.spawn(async move |this, cx| {
            let ready = cx
                .background_spawn(async move {
                    fingerprint::available(&probed) && stack_uses_reader(PAM_DIRS)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(prompt) = this.prompt.as_mut() else {
                    return;
                };
                // another request, or another account, by now
                if prompt.cookie != cookie || prompt.candidates[prompt.chosen].name != user {
                    return;
                }
                prompt.set_ready(ready);
                let still_fresh = !prompt.busy && prompt.password.is_empty();
                if prompt.finger_ready && still_fresh {
                    this.start_touch(cx);
                }
            });
        })
        .detach();
    }

    /// `CancelAuthentication` from polkitd: the caller went away.
    fn cancelled(&mut self, cookie: &str, cx: &mut Context<Self>) {
        let matches = self
            .prompt
            .as_ref()
            .map(|prompt| prompt.cookie == cookie)
            .unwrap_or(false);
        if matches {
            self.dismiss(cx);
        }
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        if let Some(prompt) = self.prompt.take() {
            log::info!("polkit: prompt dismissed");
            let _ = prompt.reply.try_send(Outcome::Dismissed);
            self.close_window(cx);
            cx.notify();
        }
    }

    /// Whether the prompt's surface can still be updated (a surface dies
    /// with its output; without this check a dead prompt would refuse
    /// every future request).
    fn window_live(&self, cx: &mut Context<Self>) -> bool {
        self.window
            .as_ref()
            .map(|window| window.update(cx, |_, _, _| {}).is_ok())
            .unwrap_or(false)
    }

    fn close_window(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.window.take() {
            crate::panel::defer_close(
                Box::new(move |cx| {
                    if let Err(err) = handle.update(cx, |_, window, _| window.remove_window()) {
                        log::error!("closing polkit prompt failed: {err:#}");
                    }
                }),
                cx,
            );
        }
    }

    /// Key routing from the prompt surface (the lock field's shape, plus
    /// escape to dismiss and arrows to change the account).
    fn handle_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        // any key drops a selection; only typing::edit keeps or makes one
        let mut selected = std::mem::take(&mut prompt.password_selected);
        if selected {
            cx.notify();
            // Escape only drops the selection, leaving the password
            if keystroke.key == "escape" {
                return;
            }
        }
        match keystroke.key.as_str() {
            "escape" | "enter" if prompt.choosing => self.toggle_accounts(cx),
            "escape" => self.dismiss(cx),
            "enter" => self.attempt(cx),
            "left" | "up" => self.cycle(-1, cx),
            "right" | "down" => self.cycle(1, cx),
            "tab" => {}
            // a password is being checked
            _ if prompt.checking() => {}
            _ => {
                let edited =
                    crate::typing::edit(&mut prompt.password, &mut selected, keystroke, cx);
                prompt.password_selected = selected;
                if edited {
                    prompt.note = None;
                    let typed = !prompt.password.is_empty();
                    // typing supersedes the fingerprint listener: the
                    // reader stops, the password path takes over. Not
                    // once PAM waits for this password
                    if typed && !prompt.awaiting {
                        prompt.touch_wait = None;
                        self.supersede_finger(cx);
                    }
                    cx.notify();
                }
            }
        }
    }

    fn toggle_accounts(&mut self, cx: &mut Context<Self>) {
        if let Some(prompt) = self.prompt.as_mut() {
            prompt.choosing = !prompt.choosing;
            cx.notify();
        }
    }

    fn cycle(&mut self, delta: i32, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.as_ref() else {
            return;
        };
        let n = prompt.candidates.len() as i32;
        self.choose(((prompt.chosen as i32 + delta + n) % n) as usize, cx);
    }

    /// Change the account. The listener is for one account, so it starts
    /// again for the one shown.
    fn choose(&mut self, chosen: usize, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        if prompt.chosen == chosen || prompt.checking() {
            return;
        }
        prompt.chosen = chosen;
        prompt.note = None;
        self.supersede_finger(cx);
        self.listen(cx);
        cx.notify();
    }

    /// Enter pressed. The empty field is the fingerprint attempt: the
    /// card auto-started a listener when it opened, so enter-on-empty
    /// with the listener running is a no-op; a typed password supersedes
    /// the listener (killing the in-flight exchange, so the submit is
    /// not held for the reader's ~30 s no-touch timeout) and runs as
    /// before. Each attempt is a fresh helper connection under the same
    /// polkitd cookie, and the BeginAuthentication method stays open
    /// across failures so the card can re-ask.
    fn attempt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.as_ref() else {
            return;
        };
        let empty = prompt.password.is_empty();
        if prompt.awaiting {
            if !empty {
                self.answer_waiting(cx);
            }
            return;
        }
        if !prompt.can_attempt() {
            // no reader, or touch is over: this would only send an empty
            // password
            return;
        }
        if prompt.busy {
            if empty || !prompt.finger {
                // the listener (or a password exchange) already runs;
                // enter adds nothing
                return;
            }
            // typed over the fingerprint attempt: kill it, then submit
            self.supersede_finger(cx);
        }
        if empty {
            self.start_touch(cx);
        } else {
            self.start_exchange(fingerprint::ReaderUse::start(), cx);
        }
    }

    /// Hand the typed password to the touch attempt waiting for it. From
    /// here it is a password check, and fails like one.
    fn answer_waiting(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        let password = std::mem::take(&mut prompt.password);
        prompt.awaiting = false;
        prompt.finger = false;
        prompt.note = None;
        if let Some(tx) = prompt.password_tx.take() {
            if let Err(err) = tx.try_send(password) {
                // the exchange is gone; its end says so
                err.into_inner().zeroize();
            }
        }
        cx.notify();
    }

    /// Start a touch attempt, once the reader is free. Started while it
    /// is busy, PAM would skip it and ask for a password, and the empty
    /// answer would end touch for this request.
    fn start_touch(&mut self, cx: &mut Context<Self>) {
        if !self.touch_waits(cx) {
            return;
        }
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        if prompt.note.is_none() {
            prompt.note = Some(AuthNote::Status(READER_BUSY.into()));
            cx.notify();
        }
        // replacing or dropping it ends the wait
        prompt.touch_wait = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(fingerprint::READER_POLL)
                    .await;
                if !this
                    .update(cx, |this, cx| this.touch_waits(cx))
                    .unwrap_or(false)
                {
                    break;
                }
            }
        }));
    }

    /// Start the touch attempt if the reader is free. True if it is still
    /// wanted, but the reader is busy.
    fn touch_waits(&mut self, cx: &mut Context<Self>) -> bool {
        let wanted = self.prompt.as_ref().is_some_and(|prompt| {
            prompt.finger_ready && !prompt.busy && prompt.password.is_empty()
        });
        if !wanted {
            return false;
        }
        match fingerprint::ReaderUse::try_start() {
            Some(reader) => {
                self.start_exchange(reader, cx);
                false
            }
            None => true,
        }
    }

    /// Kill the in-flight fingerprint exchange: the helper dies now, the
    /// worker thread's blocked read ends in a moment, and the end is
    /// marked cancelled so no error text flashes on the card.
    fn supersede_finger(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        if !(prompt.busy && prompt.finger) {
            return;
        }
        prompt.cancel_requested = true;
        if let Some(cancel) = prompt.cancel.take() {
            cancel.cancel();
        }
        prompt.busy = false;
        prompt.awaiting = false;
        prompt.password_tx = None;
        prompt.cancelled = Some(prompt.generation);
        prompt.note = None;
        cx.notify();
    }

    /// Run one helper exchange with the field as it stands: empty is the
    /// fingerprint attempt, anything typed is the password one. The
    /// helper connection is made on the worker, and its cancel handle
    /// rides back so the card can supersede the exchange mid-flight.
    /// `reader` is its use of the reader: even a typed password's PAM
    /// stack may start with it.
    fn start_exchange(&mut self, reader: fingerprint::ReaderUse, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        let candidate = prompt.candidates[prompt.chosen].clone();
        let password = std::mem::take(&mut prompt.password);
        let finger = password.is_empty();
        // a touch attempt takes a password typed later, if PAM asks
        let (password_tx, later) = if finger {
            let (tx, rx) = bounded::<String>(1);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        prompt.password_tx = password_tx;
        prompt.awaiting = false;
        prompt.busy = true;
        prompt.finger = finger;
        prompt.note = None;
        prompt.finished = None;
        prompt.cancel_requested = false;
        prompt.cancel = None;
        self.generation += 1;
        let generation = self.generation;
        prompt.generation = generation;
        let cookie = prompt.cookie.clone();
        cx.notify();

        // the cancel handle comes back while the exchange runs
        let (cancel_tx, cancel_rx) = unbounded::<HelperCancel>();
        cx.spawn(async move |this, cx| {
            while let Ok(cancel) = cancel_rx.recv().await {
                let _ = this.update(cx, |this, _| match this.prompt.as_mut() {
                    Some(prompt) if prompt.generation == generation => {
                        prompt.cancel = Some(cancel.clone());
                        if prompt.cancel_requested {
                            cancel.cancel();
                        }
                    }
                    // its card closed, or a newer exchange took over,
                    // before this one could be cancelled
                    _ => cancel.cancel(),
                });
            }
        })
        .detach();

        // PAM's info and error lines land while the exchange runs
        let (note_tx, note_rx) = unbounded::<PumpNote>();
        cx.spawn(async move |this, cx| {
            while let Ok(note) = note_rx.recv().await {
                let _ = this.update(cx, |state, cx| state.pump_note(generation, note, cx));
            }
        })
        .detach();

        cx.spawn(async move |this, cx| {
            let (end, asked) = cx
                .background_spawn(async move {
                    // run_pump is the password's last consumer: scrub
                    // the heap copy before the String frees (the lock
                    // screen's discipline; the dialog can sit through
                    // several failed attempts, each otherwise a
                    // residue copy)
                    let mut password = password;
                    let started = Instant::now();
                    let (end, asked) = run_pump(
                        &cookie,
                        &candidate.name,
                        &password,
                        later.as_ref(),
                        &note_tx,
                        &cancel_tx,
                    );
                    password.zeroize();
                    match cut_off_at(&end, asked, started) {
                        Some(last_used) => reader.cut_off(last_used),
                        None => drop(reader),
                    }
                    (end, asked)
                })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.pump_finished(generation, end, asked, cx)
            });
        })
        .detach();
    }

    /// A mid-exchange line from the helper (info/error text).
    fn pump_note(&mut self, generation: u64, note: PumpNote, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        if prompt.generation == generation && prompt.finished != Some(generation) {
            if note.wants_password {
                log::info!("polkit: PAM wants the password: waiting for it");
                prompt.awaiting = true;
                prompt.touch_wait = None;
                prompt.note = Some(AuthNote::Status(TYPE_PASSWORD.into()));
                cx.notify();
                return;
            }
            let is_error = note.is_error;
            if prompt.finger && !is_error && fingerprint::waiting(&note.text) {
                // the card says this itself
                prompt.note = None;
                cx.notify();
                return;
            }
            let text = note_text(note);
            prompt.note = Some(if is_error {
                AuthNote::Failure(text)
            } else {
                AuthNote::Status(text)
            });
            cx.notify();
        }
    }

    /// The helper exchange ended: success means the helper reported to
    /// polkitd and was accepted, so the method reply goes out; failure
    /// just re-arms the card for another try.
    fn pump_finished(
        &mut self,
        generation: u64,
        end: PumpEnd,
        asked: Asked,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        if prompt.generation != generation {
            return;
        }
        prompt.awaiting = false;
        prompt.password_tx = None;
        let next = after_touch(&end, asked, prompt.cancelled == Some(generation));
        if prompt.finger && next == AfterTouch::Stop {
            log::info!("polkit: no more touch attempts for this request ({asked:?})");
            prompt.stop_touch();
        }
        match end {
            PumpEnd::Success => {
                // the helper already reported the authentication to polkitd
                // (its SUCCESS line only follows an accepted report): the
                // method reply completes polkitd's side
                log::info!("polkit: authentication complete");
                let reply = prompt.reply.clone();
                self.prompt = None;
                let _ = reply.try_send(Outcome::Done);
                self.close_window(cx);
            }
            PumpEnd::Failure => {
                prompt.busy = false;
                prompt.finished = Some(generation);
                if prompt.finger {
                    // a no-touch timeout is not a failed password: the
                    // module's last relayed line ("Verification timed
                    // out") already says what happened. The listener
                    // re-arms only if that cannot repeat forever
                    let rearm = prompt.password.is_empty() && next == AfterTouch::Retry;
                    if rearm {
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_secs(2))
                                .await;
                            let _ = this.update(cx, |this, cx| {
                                let Some(prompt) = this.prompt.as_ref() else {
                                    return;
                                };
                                // same exchange: still empty, still
                                // unanswered, not superseded meanwhile
                                // and not another account, unprobed
                                if prompt.generation == generation
                                    && prompt.finger_ready
                                    && !prompt.busy
                                    && prompt.password.is_empty()
                                    && prompt.cancelled != Some(generation)
                                {
                                    this.start_touch(cx);
                                }
                            });
                        })
                        .detach();
                    }
                } else if !matches!(prompt.note, Some(AuthNote::Failure(_))) {
                    // PAM's own reason, such as a locked account, says more
                    prompt.note = Some(AuthNote::Failure("Wrong password. Try again.".into()));
                }
                cx.notify();
            }
            PumpEnd::Broke(reason) => {
                log::error!("polkit helper exchange failed: {reason}");
                let was_cancelled = prompt.finger && prompt.cancelled == Some(generation);
                prompt.busy = false;
                prompt.finished = Some(generation);
                // a superseded fingerprint attempt is the user typing a
                // password over it: no error, their keystrokes follow.
                // Anything else is a machine to fix
                if was_cancelled {
                    prompt.note = None;
                } else if !prompt.finger {
                    prompt.note = Some(AuthNote::Failure(
                        "The password could not be checked.".into(),
                    ));
                }
                cx.notify();
            }
        }
    }
}

/// The card: a centered panel over a full-screen scrim. Keyboard is
/// exclusive, so the field needs no focus widget: the surface's key
/// listener routes everything (lock-screen style). Clicks outside are
/// deliberately ignored (GNOME behaves the same): dismissal is escape or
/// Cancel, never a stray click.
pub struct PromptView {
    state: Entity<PolkitState>,
    focus_handle: FocusHandle,
}

impl PromptView {
    fn new(state: Entity<PolkitState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        Self {
            state,
            focus_handle,
        }
    }
}

impl Focusable for PromptView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl PromptView {
    /// The account, as a list to choose from if there is more than one.
    fn accounts(&self, prompt: &Prompt) -> gpui::AnyElement {
        let theme = crate::theme::current();
        let name = prompt.candidates[prompt.chosen].name.clone();
        if prompt.candidates.len() == 1 {
            return div()
                .flex()
                .gap_1()
                .child(div().text_color(rgb(theme.text_dim)).child("Account:"))
                .child(name)
                .into_any_element();
        }
        let state = self.state.clone();
        let row = |id: gpui::ElementId, height: f32| {
            div()
                .id(id)
                .h(px(height))
                .flex_none()
                .px(px(SPACE_MD))
                .flex()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme.surface_hover)))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(SPACE_SM))
            .child(
                row("polkit-account".into(), 44.)
                    .rounded(px(RADIUS_INNER))
                    .bg(rgb(theme.surface))
                    .on_click(move |_, _, cx| {
                        state.update(cx, |state, cx| state.toggle_accounts(cx));
                    })
                    .child(format!("Account: {name}"))
                    .child(icon("icons/chevron-down.svg", 16., theme.text)),
            )
            .when(prompt.choosing, |el| {
                el.child(
                    div()
                        .id("polkit-accounts")
                        .max_h(px(208.))
                        .overflow_y_scroll()
                        .p_1()
                        .flex()
                        .flex_col()
                        .rounded(px(RADIUS_INNER))
                        .bg(rgb(theme.inset))
                        .children(prompt.candidates.iter().enumerate().map(|(ix, candidate)| {
                            let chosen = ix == prompt.chosen;
                            let state = self.state.clone();
                            row(("polkit-account", ix).into(), 40.)
                                .rounded(px(RADIUS_CONTROL))
                                .when(chosen, |row| row.bg(rgb(theme.surface)))
                                .on_click(move |_, _, cx| {
                                    state.update(cx, |state, cx| {
                                        state.choose(ix, cx);
                                        state.toggle_accounts(cx);
                                    });
                                })
                                .child(candidate.name.clone())
                                .when(chosen, |row| {
                                    row.child(icon("icons/check.svg", 16., theme.accent))
                                })
                        })),
                )
            })
            .into_any_element()
    }
}

impl Render for PromptView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::current();
        let caps_on = window.capslock().on;
        let card = self.state.read(cx).prompt.as_ref().map(|prompt| {
            let typed = prompt.password.chars().count();
            let selected = prompt.password_selected;
            let checking = prompt.checking();
            let ready = typed > 0 && !checking;
            let reader_waiting =
                prompt.finger_ready && prompt.busy && prompt.finger && !prompt.awaiting;
            // red means the exchange failed: status text from the
            // fingerprint reader never wears it
            let failed = matches!(prompt.note, Some(AuthNote::Failure(_)));
            let status = auth_ui::status(prompt.note.as_ref(), caps_on, reader_waiting);
            let button = |id: &'static str, label: &'static str, bg: u32, text: u32| {
                div()
                    .id(id)
                    .h(px(44.))
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(RADIUS_INNER))
                    .bg(rgb(bg))
                    .text_color(rgb(text))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(label)
            };
            let (bg, text) = if ready {
                (theme.accent, theme.accent_text)
            } else {
                (theme.surface, theme.text_dim)
            };
            let cancel = self.state.clone();
            let submit = self.state.clone();
            div()
                .w(px(CARD_WIDTH))
                .p(px(SPACE_XL))
                .flex()
                .flex_col()
                .gap(px(SPACE_LG))
                .rounded(px(RADIUS_SURFACE))
                .bg(rgba(theme.panel_bg))
                .text_size(px(TEXT_BODY))
                .text_color(rgb(theme.text))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(SPACE_XS))
                        .child(
                            div()
                                .text_size(px(TEXT_TITLE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Password needed"),
                        )
                        .child(
                            div()
                                .text_size(px(TEXT_HEADING))
                                .child(prompt.message.clone()),
                        ),
                )
                .child(self.accounts(prompt))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(SPACE_SM))
                        .child(auth_ui::password_field(typed, selected, checking, failed))
                        .child(auth_ui::status_line(status)),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(SPACE_SM))
                        .child(
                            button("polkit-cancel", "Cancel", theme.surface, theme.text)
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(theme.surface_hover)))
                                .on_click(move |_, _, cx| {
                                    cancel.update(cx, |state, cx| state.dismiss(cx));
                                }),
                        )
                        .child(
                            button("polkit-continue", "Continue", bg, text).when(ready, |el| {
                                el.cursor_pointer().on_click(move |_, _, cx| {
                                    submit.update(cx, |state, cx| state.attempt(cx));
                                })
                            }),
                        ),
                )
        });

        div()
            .id("polkit")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x000000A0))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.state
                    .update(cx, |state, cx| state.handle_key(event, cx));
                // for the caps-lock line, as on the lock screen
                cx.notify();
            }))
            .on_modifiers_changed(cx.listener(|_, _, _, cx| cx.notify()))
            .children(card)
    }
}

/// One prompt surface, centered on the focused output, above everything,
/// keyboard-exclusive. Transparent: the card paints its own panel over a
/// scrim div (the lock surfaces are opaque and wallpaper-backed; this is
/// a momentary dialog, not a takeover).
fn prompt_window_options() -> WindowOptions {
    crate::surfaces::layer_shell_window(crate::surfaces::LayerSurfaceSpec {
        namespace: "kuma-polkit".into(),
        app_id: "kuma-shell-polkit".into(),
        keyboard: KeyboardInteractivity::Exclusive,
        ..Default::default()
    })
}

/// The agent task: bring the connection up, register, hold it until it
/// dies, then retry. polkitd allows exactly one agent per session
/// subject, so while the previous agent (mate-polkit) is still running
/// registration fails with "already exists" and we keep retrying: that is
/// the transition state the OS image resolves by dropping the package.
async fn run_agent(events: Sender<AgentEvent>) -> anyhow::Result<()> {
    // one system-bus connection for the shell's life: the old shape
    // minted a fresh one per retry (plus a second inside the session
    // lookup), churning zbus executor tasks every RETRY seconds on
    // every failure path
    let mut connection = loop {
        match system_connection().await {
            Ok(connection) => break connection,
            Err(err) => {
                log::error!("polkit agent: {err:#}");
                smol::Timer::after(RETRY).await;
            }
        }
    };
    loop {
        if let Err(err) = bring_up(&connection, &events).await {
            log::error!("polkit agent: {err:#}");
        }
        if connection.is_closed() {
            connection = loop {
                match system_connection().await {
                    Ok(connection) => break connection,
                    Err(err) => {
                        log::error!("polkit agent: {err:#}");
                        smol::Timer::after(RETRY).await;
                    }
                }
            };
        }
        smol::Timer::after(RETRY).await;
    }
}

async fn system_connection() -> anyhow::Result<zbus::Connection> {
    Ok(zbus::connection::Builder::system()?.build().await?)
}

async fn bring_up(
    connection: &zbus::Connection,
    events: &Sender<AgentEvent>,
) -> anyhow::Result<()> {
    let Some(session_id) = resolve_session_id(connection).await else {
        anyhow::bail!("no logind session to register for");
    };
    // a polkitd restart lands here with the agent interface still
    // served on the shared connection: re-serve from clean
    let object_server = connection.object_server();
    let _ = object_server.remove::<AgentService, _>(AGENT_PATH).await;
    object_server
        .at(
            AGENT_PATH,
            AgentService {
                events: events.clone(),
            },
        )
        .await?;
    let authority =
        zbus::Proxy::new(&connection, AUTHORITY_DEST, AUTHORITY_PATH, AUTHORITY_IFACE).await?;
    let subject = (
        "unix-session",
        HashMap::from([("session-id".to_string(), Value::from(session_id.clone()))]),
    );
    if let Err(err) = authority
        .call_method(
            "RegisterAuthenticationAgent",
            &(subject, agent_locale(), AGENT_PATH),
        )
        .await
    {
        let text = format!("{err:#}");
        if text.contains("already exists") {
            log::warn!(
                "polkit: another agent is registered for this session (mate-polkit?); retrying"
            );
        }
        anyhow::bail!("registration failed: {text}");
    }
    log::info!("polkit: agent registered for session {session_id} at {AGENT_PATH}");

    // The registration dies with polkitd, not with us: a restarted
    // polkitd comes back with no agents at all and stays that way as
    // long as our connection lives. Watch the authority's bus owner
    // and fall out to the retry loop whenever it changes, so the
    // shell re-registers after any polkitd restart.
    let dbus = zbus::Proxy::new(
        &connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await?;
    let owner: String = dbus
        .call_method("GetNameOwner", &(AUTHORITY_DEST))
        .await?
        .body()
        .deserialize()?;

    // hold until the connection dies or polkitd changes identity,
    // then report to the retry loop
    loop {
        smol::Timer::after(LIVENESS).await;
        if connection.is_closed() {
            anyhow::bail!("the system bus connection died");
        }
        let same = dbus
            .call_method("GetNameOwner", &(AUTHORITY_DEST))
            .await
            .ok()
            .and_then(|reply| reply.body().deserialize::<String>().ok())
            .is_some_and(|name| name == owner);
        if !same {
            anyhow::bail!("polkitd restarted: the registration is gone");
        }
    }
}

/// The D-Bus object polkitd calls into. The handlers only ferry events to
/// the UI: BeginAuthentication is awaited there until the card finishes,
/// so polkitd's (timeout-free) method call resolves when the user does.
struct AgentService {
    events: Sender<AgentEvent>,
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl AgentService {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        icon_name: String,
        details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> zbus::fdo::Result<()> {
        log::info!(
            "polkit: begin {action_id} ({icon_name}): {message} ({:?})",
            details.keys().collect::<Vec<_>>()
        );
        let identities: Vec<Identity> = identities
            .iter()
            .map(|(kind, details)| parse_identity(kind, details))
            .collect();
        let (reply_tx, reply_rx) = bounded::<Outcome>(1);
        let request = BeginPrompt {
            action_id,
            message,
            cookie,
            identities,
            reply: reply_tx,
        };
        if let Err(err) = self.events.send(AgentEvent::Begin(request)).await {
            return Err(zbus::fdo::Error::Failed(format!("agent ui is gone: {err}")));
        }
        match reply_rx.recv().await {
            Ok(Outcome::Done) => Ok(()),
            Ok(Outcome::Dismissed) | Err(_) => Err(zbus::fdo::Error::Failed(
                "authentication was dismissed".into(),
            )),
        }
    }

    async fn cancel_authentication(&self, cookie: String) -> zbus::fdo::Result<()> {
        let _ = self.events.try_send(AgentEvent::Cancel { cookie });
        Ok(())
    }
}

/// The session subject's id, mirroring how polkitd itself maps a
/// process to a session: the direct per-pid lookups (logind
/// GetSessionByPID, sd_pid_get_session) return nothing for the user
/// manager's processes (they sit in no session scope), so polkitd
/// falls through to uid -> the user's display session and resolves
/// every such process there, the agent's caller included. Register
/// for that same display session: anything else is refused with
/// "Passed session and the session the caller is in differs". The
/// inherited env var is the last resort (for user services it
/// carries greetd's vestigial session id; it only agrees with the
/// display session by accident).
async fn resolve_session_id(connection: &zbus::Connection) -> Option<String> {
    let manager = zbus::Proxy::new(
        connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await
    .ok()?;
    let uid = unsafe { libc::getuid() };
    if let Ok(reply) = manager.call_method("GetUser", &(uid as u32)).await {
        if let Ok(user_path) = reply
            .body()
            .deserialize::<zbus::zvariant::OwnedObjectPath>()
        {
            let user = zbus::Proxy::new(
                &connection,
                "org.freedesktop.login1",
                user_path,
                "org.freedesktop.login1.User",
            )
            .await
            .ok()?;
            if let Ok(display) = user
                .get_property::<(String, zbus::zvariant::OwnedObjectPath)>("Display")
                .await
            {
                if !display.0.is_empty() {
                    return Some(display.0);
                }
            }
        }
    }
    let id = std::env::var("XDG_SESSION_ID").ok()?;
    (!id.is_empty()).then_some(id)
}

/// The locale for polkitd's message localization: LANG without the
/// codeset ("en_US.UTF-8" registers as "en_US"), like the glib agents.
fn agent_locale() -> String {
    let locale = std::env::var("LANG")
        .unwrap_or_default()
        .split('.')
        .next()
        .unwrap_or("C")
        .to_string();
    if locale.is_empty() {
        "C".to_string()
    } else {
        locale
    }
}

/// A line PAM sent mid-exchange, for the card's note area.
struct PumpNote {
    text: String,
    is_error: bool,
    /// PAM is waiting for the password, in a touch attempt
    wants_password: bool,
}

impl PumpNote {
    fn new(text: String, is_error: bool) -> Self {
        Self {
            text,
            is_error,
            wants_password: false,
        }
    }

    fn wants_password() -> Self {
        Self {
            text: String::new(),
            is_error: false,
            wants_password: true,
        }
    }
}

fn note_text(note: PumpNote) -> SharedString {
    if note.is_error {
        SharedString::from(format!("pam: {}", note.text))
    } else {
        SharedString::from(note.text)
    }
}

/// How the helper exchange ended.
#[derive(Clone, Debug, PartialEq)]
enum PumpEnd {
    Success,
    Failure,
    Broke(String),
}

/// What PAM asked for during an exchange.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Asked {
    /// a finger
    finger: bool,
    /// when it last did
    finger_at: Option<Instant>,
    /// something else, after a finger: the reader is done, and the stack
    /// wants a password
    other_after_finger: bool,
}

/// What follows a touch attempt.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AfterTouch {
    Retry,
    /// no more touch for this request
    Stop,
    /// it worked, or a password took over
    Nothing,
}

/// Only an attempt that used the reader and nothing else is retried. Any
/// other may have sent an empty password, or will on its next try, and
/// PAM may count each one toward a lockout.
fn after_touch(end: &PumpEnd, asked: Asked, cancelled: bool) -> AfterTouch {
    match end {
        PumpEnd::Success => AfterTouch::Nothing,
        _ if asked.other_after_finger => AfterTouch::Stop,
        // cut short, so what it had not asked yet says nothing
        _ if cancelled => AfterTouch::Nothing,
        PumpEnd::Failure if asked.finger => AfterTouch::Retry,
        _ => AfterTouch::Stop,
    }
}

/// When an exchange last used the reader, if it ended without PAM
/// finishing. The helper does not notice, and keeps the reader until its
/// check times out. Once PAM asks for something else after a finger, or
/// answers, the reader is free.
fn cut_off_at(end: &PumpEnd, asked: Asked, started: Instant) -> Option<Instant> {
    match end {
        PumpEnd::Broke(_) if !asked.other_after_finger => Some(asked.finger_at.unwrap_or(started)),
        _ => None,
    }
}

/// What the card says when PAM is waiting for the password.
const TYPE_PASSWORD: &str = "Type your password to continue.";

/// Where PAM's service files are, in the order PAM looks.
const PAM_DIRS: &[&str] = &["/etc/pam.d", "/usr/lib/pam.d"];

/// Whether the admin prompt's PAM stack uses the fingerprint reader.
/// Without pam_fprintd there, a touch attempt could only reach the
/// password question, so the card does not start one (#184).
fn stack_uses_reader(dirs: &[&str]) -> bool {
    uses_module(dirs, "polkit-1", "pam_fprintd", 0)
}

/// Whether a service's `auth` lines name a module, following `include`,
/// `substack`, and `@include`. Unreadable files name nothing.
fn uses_module(dirs: &[&str], service: &str, module: &str, depth: u8) -> bool {
    if depth > 8 || service.contains('/') && !service.starts_with('/') {
        return false;
    }
    let text = if service.starts_with('/') {
        std::fs::read_to_string(service).ok()
    } else {
        dirs.iter()
            .find_map(|dir| std::fs::read_to_string(format!("{dir}/{service}")).ok())
    };
    let Some(text) = text else {
        return false;
    };
    text.lines().any(|line| {
        let line = line.split('#').next().unwrap_or_default();
        let mut words = line.split_whitespace();
        let Some(kind) = words.next() else {
            return false;
        };
        if kind == "@include" {
            return words
                .next()
                .is_some_and(|next| uses_module(dirs, next, module, depth + 1));
        }
        if kind.trim_start_matches('-') != "auth" {
            return false;
        }
        // a [value=action ...] control can hold spaces
        let mut control = words.next().unwrap_or_default().to_string();
        if control.starts_with('[') {
            while !control.ends_with(']') {
                let Some(word) = words.next() else {
                    return false;
                };
                control.push(' ');
                control.push_str(word);
            }
        }
        let Some(target) = words.next() else {
            return false;
        };
        if control == "include" || control == "substack" {
            return uses_module(dirs, target, module, depth + 1);
        }
        let name = target.rsplit('/').next().unwrap_or(target);
        name.strip_suffix(".so").unwrap_or(name) == module
    })
}

/// What the card says while it waits to use the reader.
const READER_BUSY: &str = "Fingerprint reader busy. Type your password.";

/// Where distros put the setuid helper (Fedora ships the first).
const HELPER_BINARIES: [&str; 2] = [
    "/usr/lib/polkit-1/polkit-agent-helper-1",
    "/usr/libexec/polkit-agent-helper-1",
];

/// How long one helper exchange may take before the wrapper ends it.
const HELPER_EXCHANGE_TIMEOUT: std::time::Duration = fingerprint::EXCHANGE_TIMEOUT;

/// How to kill an in-flight helper exchange. The pump thread blocks on
/// its read; both arms end that read from outside it: the socket's
/// clone shuts the shared connection down, the setuid child's death
/// closes its pipes.
#[derive(Clone)]
enum HelperCancel {
    Socket(Arc<UnixStream>),
    Child(Arc<Mutex<Option<std::process::Child>>>),
}

impl HelperCancel {
    /// Kill the exchange: the pump thread's next read fails and the
    /// exchange ends as Broke (the card keeps that end silent).
    fn cancel(&self) {
        match self {
            HelperCancel::Socket(stream) => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            HelperCancel::Child(slot) => {
                if let Some(mut child) = slot.lock().unwrap().take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }

    /// Reap the setuid child after a natural end (its stdout closed, or
    /// the timeout wrapper fired): no zombie. The socket arm has
    /// nothing to reap.
    ///
    /// Only the worker may call this, as it waits for the helper. It was
    /// once done on drop too, so the card's copy made the whole shell
    /// wait for a touch.
    fn reap(&self) {
        let HelperCancel::Child(slot) = self else {
            return;
        };
        // not held during the wait, or cancelling would wait too
        let child = slot.lock().unwrap().take();
        if let Some(mut child) = child {
            let _ = child.wait();
        }
    }
}

/// One connected helper session: the identify lines to send, the
/// connected pipes, and the way to kill it.
struct HelperSession {
    identify: Vec<String>,
    reader: Box<dyn std::io::Read + Send>,
    writer: Box<dyn std::io::Write + Send>,
    cancel: HelperCancel,
}

/// Connect to the helper: the socket-activated one (username line, then
/// the cookie line over the socket) when the unit is up, else the
/// setuid spawn (username as argv[1], the cookie line on stdin), which
/// is what kumaOS runs. Blocking on purpose: it runs on a background
/// executor thread like every other subprocess read. Bounded too: a
/// PAM stack that hangs (a wedged LDAP lookup) must not pin the thread
/// forever, so the exchange rides `timeout` with a kill-after (a helper
/// that hangs and ignores SIGTERM still ends) in spawn mode and socket
/// timeouts in socket mode, like the bluetooth acts' `timeout` wrappers.
fn helper_session(user: &str, cookie: &str) -> Result<HelperSession, String> {
    if std::path::Path::new(HELPER_SOCKET).exists() {
        match UnixStream::connect(HELPER_SOCKET) {
            Ok(stream) => {
                let _ = stream.set_read_timeout(Some(HELPER_EXCHANGE_TIMEOUT));
                let _ = stream.set_write_timeout(Some(HELPER_EXCHANGE_TIMEOUT));
                let writer = match stream.try_clone() {
                    Ok(clone) => clone,
                    Err(err) => {
                        return Err(format!("cannot clone the helper socket: {err}"));
                    }
                };
                let cancel = match stream.try_clone() {
                    Ok(clone) => clone,
                    Err(err) => {
                        return Err(format!("cannot clone the helper socket: {err}"));
                    }
                };
                return Ok(HelperSession {
                    identify: vec![user.to_string(), cookie.to_string()],
                    reader: Box::new(stream),
                    writer: Box::new(writer),
                    cancel: HelperCancel::Socket(Arc::new(cancel)),
                });
            }
            Err(err) => log::warn!(
                "polkit: the helper socket exists but connect failed: {err}; spawning the setuid helper"
            ),
        }
    }
    let Some(helper) = HELPER_BINARIES
        .iter()
        .map(std::path::Path::new)
        .find(|path| path.exists())
    else {
        return Err("no polkit agent helper is available".into());
    };
    let child = std::process::Command::new("timeout")
        .arg("-k")
        .arg("5")
        .arg(HELPER_EXCHANGE_TIMEOUT.as_secs().to_string())
        .arg(helper)
        .arg(user)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => return Err(format!("cannot start the helper: {err}")),
    };
    let writer = match child.stdin.take() {
        Some(stdin) => stdin,
        None => return Err("the helper has no stdin".into()),
    };
    let reader = match child.stdout.take() {
        Some(stdout) => stdout,
        None => return Err("the helper has no stdout".into()),
    };
    Ok(HelperSession {
        identify: vec![cookie.to_string()],
        reader: Box::new(reader),
        writer: Box::new(writer),
        cancel: HelperCancel::Child(Arc::new(Mutex::new(Some(child)))),
    })
}

/// One helper exchange: connect, hand the cancel handle back (the card
/// holds it from this moment), then run the line protocol. Blocking on
/// purpose: it runs on a background executor thread like every other
/// subprocess read.
fn run_pump(
    cookie: &str,
    user: &str,
    password: &str,
    later: Option<&Receiver<String>>,
    notes: &Sender<PumpNote>,
    cancel_tx: &Sender<HelperCancel>,
) -> (PumpEnd, Asked) {
    let mut session = match helper_session(user, cookie) {
        Ok(session) => session,
        Err(reason) => return (PumpEnd::Broke(reason), Asked::default()),
    };
    // the card can supersede the exchange from here on
    let _ = cancel_tx.try_send(session.cancel.clone());
    let identify: Vec<&str> = session.identify.iter().map(String::as_str).collect();
    let (end, asked) = pump_conversation(
        BufReader::new(session.reader),
        &mut session.writer,
        &identify,
        password,
        later,
        notes,
    );
    if password.is_empty() && end != PumpEnd::Success {
        // a touch attempt can end with the helper still waiting for an
        // answer, and the card's handle would keep its socket open
        session.cancel.cancel();
    }
    // the setuid helper ends at EOF; reap it so nothing lingers
    session.cancel.reap();
    (end, asked)
}

/// The line protocol over an established helper connection: write the
/// identify lines, then answer prompt lines with the pre-typed password.
/// An empty one makes it a touch attempt, and `later` is where the
/// password comes from if PAM asks for one. Also reports what PAM asked
/// for.
fn pump_conversation<R: std::io::Read, W: std::io::Write>(
    mut reader: BufReader<R>,
    writer: &mut W,
    identify: &[&str],
    password: &str,
    later: Option<&Receiver<String>>,
    notes: &Sender<PumpNote>,
) -> (PumpEnd, Asked) {
    let mut asked = Asked::default();
    let end = pump_lines(
        &mut reader,
        writer,
        identify,
        password,
        later,
        notes,
        &mut asked,
    );
    (end, asked)
}

fn pump_lines<R: std::io::Read, W: std::io::Write>(
    reader: &mut BufReader<R>,
    writer: &mut W,
    identify: &[&str],
    password: &str,
    later: Option<&Receiver<String>>,
    notes: &Sender<PumpNote>,
    asked: &mut Asked,
) -> PumpEnd {
    for line in identify {
        if let Err(err) = write_line(writer, line) {
            return PumpEnd::Broke(format!("cannot identify to the helper: {err}"));
        }
    }
    // the typed password answers the first secret prompt that is not a
    // pam_fprintd status line: the fingerprint module's "place your
    // finger" prompts arrive as secret questions too, but they ignore
    // their answers, so an empty line goes out, the text rides to the
    // card as a note, and the password is saved for the real secret
    // prompt behind it. A re-ask (second factor, forced rotation) and a
    // plain-text (echo) prompt have no pre-typed answer: an empty line
    // goes out and PAM fails honestly.
    //
    // A touch attempt never answers a password question with nothing,
    // and never leaves one unanswered: PAM counts both as a wrong
    // password (#184). It asks the card instead, and the password typed
    // there answers in this same exchange. Without `later` there is no
    // one to ask, and the attempt ends. A plain-text (echo) question
    // ends it too: there is nothing to answer it with.
    let mut touch = password.is_empty();
    let mut typed: Option<zeroize::Zeroizing<String>> = None;
    let mut answered = false;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => return PumpEnd::Broke("the helper closed the connection".into()),
            Ok(_) => {}
            Err(err) => return PumpEnd::Broke(err.to_string()),
        }
        // the reference agent compresses the whole line, then matches
        // the token: the separator space is real, the value was escaped
        match parse_helper_line(&unescape_line(line.trim_end_matches('\n'))) {
            HelperLine::Prompt { text, echo } => {
                let finger = fingerprint::finger_prompt(&text);
                if finger {
                    asked.finger = true;
                    asked.finger_at = Some(Instant::now());
                } else if asked.finger {
                    asked.other_after_finger = true;
                }
                if touch && !finger {
                    let Some(later) = later.filter(|_| !echo && !answered) else {
                        return PumpEnd::Failure;
                    };
                    let _ = notes.try_send(PumpNote::wants_password());
                    match later.recv_blocking() {
                        Ok(password) => typed = Some(zeroize::Zeroizing::new(password)),
                        Err(_) => return PumpEnd::Broke("the card closed".into()),
                    }
                    touch = false;
                }
                let answer: &str = if finger {
                    let _ = notes.try_send(PumpNote::new(text.clone(), false));
                    ""
                } else if echo {
                    ""
                } else if answered {
                    ""
                } else {
                    answered = true;
                    typed.as_deref().map_or(password, String::as_str)
                };
                if let Err(err) = write_line(writer, answer) {
                    return PumpEnd::Broke(err.to_string());
                }
            }
            // pam_fprintd 1.94 asks for a finger with these, not with a
            // question
            HelperLine::Info(text) => {
                note_finger(&text, asked);
                let _ = notes.try_send(PumpNote::new(text, false));
            }
            HelperLine::Error(text) => {
                note_finger(&text, asked);
                let _ = notes.try_send(PumpNote::new(text, true));
            }
            HelperLine::Success => return PumpEnd::Success,
            HelperLine::Failure => return PumpEnd::Failure,
            HelperLine::Unknown(line) => {
                return PumpEnd::Broke(format!("unknown line from the helper: {line:?}"));
            }
        }
    }
}

/// A finger prompt sent as a message: the reader is in use.
fn note_finger(text: &str, asked: &mut Asked) {
    if fingerprint::finger_prompt(text) {
        asked.finger = true;
        asked.finger_at = Some(Instant::now());
    }
}

fn write_line<W: std::io::Write>(stream: &mut W, line: &str) -> std::io::Result<()> {
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\n")
}

/// One parsed helper line (the value after the token is unescaped).
#[derive(Clone, Debug, PartialEq)]
enum HelperLine {
    /// a question; echo says whether the answer shows on screen
    Prompt {
        text: String,
        echo: bool,
    },
    Info(String),
    Error(String),
    Success,
    Failure,
    Unknown(String),
}

fn parse_helper_line(line: &str) -> HelperLine {
    if let Some(text) = line.strip_prefix("PAM_PROMPT_ECHO_OFF ") {
        return HelperLine::Prompt {
            text: text.to_string(),
            echo: false,
        };
    }
    if let Some(text) = line.strip_prefix("PAM_PROMPT_ECHO_ON ") {
        return HelperLine::Prompt {
            text: text.to_string(),
            echo: true,
        };
    }
    if let Some(text) = line.strip_prefix("PAM_ERROR_MSG ") {
        return HelperLine::Error(text.to_string());
    }
    if let Some(text) = line.strip_prefix("PAM_TEXT_INFO ") {
        return HelperLine::Info(text.to_string());
    }
    if line.starts_with("SUCCESS") {
        return HelperLine::Success;
    }
    if line.starts_with("FAILURE") {
        return HelperLine::Failure;
    }
    HelperLine::Unknown(line.to_string())
}

/// The `g_strcompress` half of glib's escaping: the helper's prompt text
/// arrives with backslash escapes (`\n`, `\t`, `\\`, `\OOO` octal);
/// unknown escapes pass the letter through.
fn unescape_line(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        match bytes[i] {
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'\\' => out.push(b'\\'),
            b'"' => out.push(b'"'),
            b'0'..=b'7' => {
                let mut value = 0u32;
                let mut digits = 0;
                while digits < 3 && i < bytes.len() && (b'0'..=b'7').contains(&bytes[i]) {
                    value = value * 8 + (bytes[i] - b'0') as u32;
                    i += 1;
                    digits += 1;
                }
                out.push(value as u8);
                continue;
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The identities polkitd offers, reduced to what we can act on.
#[derive(Clone, Debug, PartialEq)]
enum Identity {
    UnixUser(u32),
    UnixGroup(u32),
    Other(String),
}

fn parse_identity(kind: &str, details: &HashMap<String, OwnedValue>) -> Identity {
    let number = |key: &str| -> Option<u32> {
        let value = Value::from(details.get(key)?.clone());
        match value {
            Value::U32(number) => Some(number),
            Value::I32(number) if number >= 0 => Some(number as u32),
            _ => None,
        }
    };
    match kind {
        "unix-user" => {
            number("uid").map_or_else(|| Identity::Other(kind.into()), Identity::UnixUser)
        }
        "unix-group" => {
            number("gid").map_or_else(|| Identity::Other(kind.into()), Identity::UnixGroup)
        }
        other => Identity::Other(other.into()),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Candidate {
    name: String,
    uid: u32,
}

/// The users who could answer: direct unix-user identities land as
/// themselves, a unix-group identity expands to its members (polkitd's
/// admin identities on kumaOS are `unix-group:wheel`). Deduped by uid,
/// in the order the identities arrived.
fn resolve_candidates(identities: &[Identity], passwd: &str, group: &str) -> Vec<Candidate> {
    let users = passwd_entries(passwd);
    let mut candidates: Vec<Candidate> = Vec::new();
    for identity in identities {
        match identity {
            Identity::UnixUser(uid) => {
                if let Some((name, _)) = users.iter().find(|(_, id)| id == uid) {
                    push_candidate(&mut candidates, name.clone(), *uid);
                } else {
                    log::warn!("polkit: uid {uid} has no passwd entry");
                }
            }
            Identity::UnixGroup(gid) => {
                let Some((group_name, members)) = group_entry(group, *gid) else {
                    log::warn!("polkit: group with gid {gid} is not in /etc/group");
                    continue;
                };
                log::info!("polkit: candidates from group {group_name}");
                for member in members {
                    match users.iter().find(|(name, _)| *name == member) {
                        Some((_, uid)) => push_candidate(&mut candidates, member, *uid),
                        None => log::warn!("polkit: group member {member} has no passwd entry"),
                    }
                }
            }
            Identity::Other(kind) => log::warn!("polkit: ignoring identity kind {kind}"),
        }
    }
    candidates
}

fn push_candidate(candidates: &mut Vec<Candidate>, name: String, uid: u32) {
    if !candidates.iter().any(|candidate| candidate.uid == uid) {
        candidates.push(Candidate { name, uid });
    }
}

/// (name, uid) pairs from /etc/passwd text.
fn passwd_entries(text: &str) -> Vec<(String, u32)> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?.to_string();
            let _ = fields.next()?;
            let uid = fields.next()?.parse().ok()?;
            Some((name, uid))
        })
        .collect()
}

/// The (name, members) of the /etc/group entry with this gid.
fn group_entry(text: &str, gid: u32) -> Option<(String, Vec<String>)> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() >= 4 && fields[2].parse::<u32>().ok() == Some(gid) {
                Some((
                    fields[0].to_string(),
                    fields[3]
                        .split(',')
                        .filter(|member| !member.is_empty())
                        .map(String::from)
                        .collect(),
                ))
            } else {
                None
            }
        })
        .next()
}

fn passwd_text() -> String {
    std::fs::read_to_string("/etc/passwd").unwrap_or_default()
}

fn group_text() -> String {
    std::fs::read_to_string("/etc/group").unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn unescape_handles_glib_escapes() {
        assert_eq!(unescape_line("Password: "), "Password: ");
        // g_strescape: newline, tab, backslash, octal
        assert_eq!(unescape_line("a\\nb"), "a\nb");
        assert_eq!(unescape_line("a\\tb"), "a\tb");
        assert_eq!(unescape_line("a\\\\b"), "a\\b");
        assert_eq!(unescape_line("\\101\\102\\103"), "ABC");
        // a lone trailing backslash passes through
        assert_eq!(unescape_line("x\\"), "x\\");
    }

    #[test]
    fn helper_lines_parse() {
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_OFF Password: "),
            HelperLine::Prompt {
                text: "Password: ".into(),
                echo: false
            }
        );
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_ON login: "),
            HelperLine::Prompt {
                text: "login: ".into(),
                echo: true
            }
        );
        assert_eq!(
            parse_helper_line("PAM_ERROR_MSG wrong password"),
            HelperLine::Error("wrong password".into())
        );
        assert_eq!(
            parse_helper_line("PAM_TEXT_INFO hello"),
            HelperLine::Info("hello".into())
        );
        assert_eq!(parse_helper_line("SUCCESS"), HelperLine::Success);
        assert_eq!(parse_helper_line("FAILURE"), HelperLine::Failure);
        assert!(matches!(parse_helper_line("junk"), HelperLine::Unknown(_)));
    }

    #[test]
    fn passwd_and_group_text_parse() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nmartin:x:1000:1000::/home/martin:/bin/zsh\n";
        let users = passwd_entries(passwd);
        assert_eq!(users[0], ("root".into(), 0));
        assert_eq!(users[1], ("martin".into(), 1000));
        let group = "wheel:x:10:martin\nkuma:x:2000:\n";
        let (name, members) = group_entry(group, 10).unwrap();
        assert_eq!(name, "wheel");
        assert_eq!(members, vec!["martin"]);
        assert!(group_entry(group, 99).is_none());
    }

    #[test]
    fn candidates_expand_groups_and_dedup() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nmartin:x:1000:1000::/home/martin:\n";
        let group = "wheel:x:10:martin\n";
        let identities = vec![Identity::UnixGroup(10), Identity::UnixUser(1000)];
        let candidates = resolve_candidates(&identities, passwd, group);
        // the direct unix-user identity dedups against the group member
        assert_eq!(
            candidates,
            vec![Candidate {
                name: "martin".into(),
                uid: 1000
            }]
        );
        // unknown identity kinds are ignored, not fatal
        let candidates = resolve_candidates(&[Identity::Other("netgroup".into())], passwd, group);
        assert!(candidates.is_empty());
    }

    #[test]
    fn identity_details_parse() {
        let mut details = HashMap::new();
        details.insert(
            "uid".to_string(),
            OwnedValue::try_from(Value::U32(1000)).unwrap(),
        );
        assert_eq!(
            parse_identity("unix-user", &details),
            Identity::UnixUser(1000)
        );
        let mut details = HashMap::new();
        details.insert(
            "gid".to_string(),
            OwnedValue::try_from(Value::I32(10)).unwrap(),
        );
        assert_eq!(
            parse_identity("unix-group", &details),
            Identity::UnixGroup(10)
        );
        assert_eq!(
            parse_identity("unix-netgroup", &HashMap::new()),
            Identity::Other("unix-netgroup".into())
        );
    }

    #[test]
    fn pump_finger_prompt_takes_empty_then_password() {
        // the fingerprint exchange on this machine's stack: pam_fprintd
        // asks first (its status line is a secret prompt whose answer
        // is ignored), then pam_unix asks for the real password. The
        // finger prompt must get an empty line (never the password)
        // and a note on the card, and the password must be saved for
        // the prompt that actually reads it.
        let (ours, theirs) = UnixStream::pair().unwrap();
        let helper = std::thread::spawn(move || {
            let mut writer = theirs.try_clone().unwrap();
            let mut reader = BufReader::new(theirs);
            for _ in 0..2 {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
            }
            writeln!(
                writer,
                "PAM_PROMPT_ECHO_OFF Place your finger on the fingerprint reader"
            )
            .unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "\n", "the finger prompt must get an empty answer");
            writeln!(writer, "PAM_PROMPT_ECHO_OFF Password: ").unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "opensesame\n", "the password goes to the real prompt");
            writeln!(writer, "SUCCESS").unwrap();
        });
        let (notes_tx, notes_rx) = unbounded();
        let mut writer = ours.try_clone().unwrap();
        let (end, _) = pump_conversation(
            BufReader::new(ours),
            &mut writer,
            &["martin", "cookie-1"],
            "opensesame",
            None,
            &notes_tx,
        );
        assert_eq!(end, PumpEnd::Success);
        helper.join().unwrap();
        drop(notes_tx);
        let note = notes_rx.recv_blocking().unwrap();
        assert!(note.text.contains("finger"));
        assert!(!note.is_error);
        // and nothing else followed it
        assert!(notes_rx.recv_blocking().is_err());
    }

    const FINGER: &str = "Place your finger on the fingerprint reader";

    /// Run a touch attempt against a helper that asks `prompts` (a `?`
    /// in front shows what is typed) and then fails. Returns the answers
    /// it got, and what follows.
    fn touch(prompts: &[&str]) -> (Vec<String>, AfterTouch) {
        let (answers, end, asked) = touch_with(prompts, None);
        (answers, after_touch(&end, asked, false))
    }

    /// The same, with `later` as where a typed password comes from. A
    /// `!` in front of a prompt sends it as an info line, as pam_fprintd
    /// 1.94 does, and it gets no answer.
    fn touch_with(
        prompts: &[&str],
        later: Option<&Receiver<String>>,
    ) -> (Vec<String>, PumpEnd, Asked) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let prompts: Vec<String> = prompts.iter().map(|prompt| prompt.to_string()).collect();
        let helper = std::thread::spawn(move || {
            let mut writer = theirs.try_clone().unwrap();
            let mut reader = BufReader::new(theirs);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut answers = Vec::new();
            for prompt in prompts {
                if let Some(text) = prompt.strip_prefix('!') {
                    writeln!(writer, "PAM_TEXT_INFO {text}").unwrap();
                    continue;
                }
                let sent = match prompt.strip_prefix('?') {
                    Some(text) => writeln!(writer, "PAM_PROMPT_ECHO_ON {text}"),
                    None => writeln!(writer, "PAM_PROMPT_ECHO_OFF {prompt}"),
                };
                let mut line = String::new();
                if sent.is_err() || reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return answers;
                }
                answers.push(line);
            }
            let _ = writeln!(writer, "FAILURE");
            answers
        });
        let (notes, _notes_rx) = unbounded();
        let mut writer = ours.try_clone().unwrap();
        let (end, asked) = pump_conversation(
            BufReader::new(ours),
            &mut writer,
            &["cookie-1"],
            "",
            later,
            &notes,
        );
        drop(writer);
        (helper.join().unwrap(), end, asked)
    }

    #[test]
    fn touch_is_retried_only_after_the_reader_alone() {
        use AfterTouch::{Retry, Stop};
        let empty = |n: usize| vec!["\n".to_string(); n];
        // with nowhere to get a password, a password question ends it
        // unanswered: never with an empty password (#184)
        assert_eq!(touch(&["Password: "]), (empty(0), Stop));
        assert_eq!(touch(&[FINGER]), (empty(1), Retry));
        assert_eq!(
            touch(&[FINGER, "Verification timed out"]),
            (empty(2), Retry)
        );
        assert_eq!(touch(&[FINGER, "Password: "]), (empty(1), Stop));
        // pam_fprintd 1.94's info lines count as finger prompts
        let info = format!("!{FINGER}");
        assert_eq!(touch(&[&info]), (empty(0), Retry));
        assert_eq!(touch(&[&info, "Password: "]), (empty(0), Stop));
        assert_eq!(touch(&["?Code: "]), (empty(0), Stop));
        assert_eq!(touch(&[FINGER, "?Code: "]), (empty(1), Stop));
        assert_eq!(touch(&[]), (empty(0), Stop));
    }

    #[test]
    fn a_touch_waits_for_the_typed_password_instead_of_answering_empty() {
        // kumaOS's default stack (no pam_fprintd), and pam_fprintd 1.94
        // giving up on the reader: either way PAM asks for the password,
        // and only the typed one may answer it (#184)
        let info = format!("!{FINGER}");
        for prompts in [vec!["Password: "], vec![info.as_str(), "Password: "]] {
            let (tx, rx) = bounded::<String>(1);
            tx.try_send("opensesame".into()).unwrap();
            let (answers, end, asked) = touch_with(&prompts, Some(&rx));
            assert_eq!(answers, ["opensesame\n"], "{prompts:?}");
            assert_eq!(end, PumpEnd::Failure);
            assert_eq!(asked.finger, prompts.len() == 2);
        }
        // a second question after it still gets nothing typed
        let (tx, rx) = bounded::<String>(1);
        tx.try_send("opensesame".into()).unwrap();
        let (answers, _, _) = touch_with(&["Password: ", "Code: "], Some(&rx));
        assert_eq!(answers, ["opensesame\n", "\n"]);
    }

    #[test]
    fn a_closed_card_answers_nothing() {
        let (tx, rx) = bounded::<String>(1);
        drop(tx);
        let (answers, end, _) = touch_with(&["Password: "], Some(&rx));
        assert!(answers.is_empty());
        assert!(matches!(end, PumpEnd::Broke(_)));
        // and a plain-text question has nothing to answer it with
        let (_tx, rx) = bounded::<String>(1);
        let (answers, end, _) = touch_with(&["?Code: "], Some(&rx));
        assert!(answers.is_empty());
        assert_eq!(end, PumpEnd::Failure);
    }

    #[test]
    fn touch_needs_pam_fprintd_in_the_admin_stack() {
        let dir = std::env::temp_dir().join(format!("kuma-pam-{}", std::process::id()));
        let etc = dir.join("etc");
        let lib = dir.join("lib");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        let write = |path: &std::path::Path, text: &str| std::fs::write(path, text).unwrap();
        let dirs = [etc.to_str().unwrap(), lib.to_str().unwrap()];
        let dirs = dirs.as_slice();
        // no file at all
        assert!(!stack_uses_reader(dirs));
        // Fedora's shape: polkit-1 includes system-auth
        write(
            &lib.join("polkit-1"),
            "#%PAM-1.0\nauth       include      system-auth\n",
        );
        write(
            &etc.join("system-auth"),
            "auth required pam_faillock.so preauth silent\n\
             auth sufficient pam_unix.so nullok\n\
             account required pam_unix.so\n\
             # auth sufficient pam_fprintd.so\n",
        );
        assert!(
            !stack_uses_reader(dirs),
            "kumaOS's default: faillock, no reader"
        );
        write(
            &etc.join("system-auth"),
            "auth        [success=done default=ignore]   /usr/lib64/security/pam_fprintd.so\n\
             auth sufficient pam_unix.so\n",
        );
        assert!(stack_uses_reader(dirs), "with-fingerprint");
        // only auth lines count, and /etc wins over /usr/lib
        write(
            &etc.join("polkit-1"),
            "session optional pam_fprintd.so\n@include common-auth\n",
        );
        assert!(!stack_uses_reader(dirs));
        write(&etc.join("common-auth"), "-auth substack fingerprint\n");
        write(&etc.join("fingerprint"), "auth sufficient pam_fprintd.so\n");
        assert!(stack_uses_reader(dirs), "Debian's @include and substack");
        // a loop ends
        write(&etc.join("fingerprint"), "auth include common-auth\n");
        assert!(!stack_uses_reader(dirs));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_translated_finger_prompt_is_never_retried() {
        // pam_fprintd's own translations, which finger_prompt misses
        let french = "Placez votre doigt sur le lecteur d’empreintes";
        let japanese = "指紋読取装置に指を置いてください";
        for prompt in [french, japanese] {
            assert!(!fingerprint::finger_prompt(prompt));
            assert_eq!(touch(&[prompt]).1, AfterTouch::Stop);
            assert_eq!(touch(&[prompt, "Mot de passe : "]).1, AfterTouch::Stop);
        }
        // German names the finger, but not the timeout
        let german = "Legen Sie Ihren Finger auf den Fingerabdruckleser";
        assert!(fingerprint::finger_prompt(german));
        let timed_out = "Zeitüberschreitung bei der Verifizierung";
        assert_eq!(touch(&[german, timed_out]).1, AfterTouch::Stop);
    }

    #[test]
    fn a_cancelled_touch_does_not_stop_the_next_one() {
        let broke = PumpEnd::Broke("the helper closed the connection".into());
        let reader = Asked {
            finger: true,
            ..Asked::default()
        };
        let both = Asked {
            finger: true,
            other_after_finger: true,
            ..Asked::default()
        };
        for asked in [Asked::default(), reader] {
            assert_eq!(after_touch(&broke, asked, true), AfterTouch::Nothing);
            assert_eq!(after_touch(&broke, asked, false), AfterTouch::Stop);
        }
        // unless it had already reached the password
        assert_eq!(after_touch(&PumpEnd::Failure, both, true), AfterTouch::Stop);
        assert_eq!(
            after_touch(&PumpEnd::Success, both, false),
            AfterTouch::Nothing
        );
    }

    #[test]
    fn stopped_touch_stays_stopped_and_passwords_still_work() {
        let (reply, _replies) = unbounded();
        let mut prompt = Prompt {
            cookie: "cookie-1".into(),
            message: String::new(),
            candidates: Vec::new(),
            chosen: 0,
            choosing: false,
            password: String::new(),
            password_selected: false,
            busy: false,
            finger: false,
            finger_ready: false,
            touch_stopped: false,
            touch_wait: None,
            awaiting: false,
            password_tx: None,
            cancel: None,
            cancel_requested: false,
            cancelled: None,
            note: None,
            generation: 0,
            finished: None,
            reply,
        };
        prompt.set_ready(true);
        assert!(prompt.can_attempt());
        prompt.stop_touch();
        assert!(!prompt.can_attempt(), "Enter on an empty field");
        // another account's probe, and the first one's again
        for _ in 0..2 {
            prompt.set_ready(true);
            assert!(!prompt.can_attempt());
        }
        prompt.password.push_str("opensesame");
        assert!(prompt.can_attempt());
    }

    #[test]
    fn only_a_cut_off_check_keeps_the_reader() {
        let started = Instant::now();
        let asked_at = started + Duration::from_secs(3);
        let broke = PumpEnd::Broke("the helper closed the connection".into());
        let reader = Asked {
            finger: true,
            finger_at: Some(asked_at),
            ..Asked::default()
        };
        // cut off before it asked: it may be about to
        assert_eq!(cut_off_at(&broke, Asked::default(), started), Some(started));
        assert_eq!(cut_off_at(&broke, reader, started), Some(asked_at));
        // PAM is past the reader, or done
        let past = Asked {
            other_after_finger: true,
            ..reader
        };
        assert_eq!(cut_off_at(&broke, past, started), None);
        assert_eq!(cut_off_at(&PumpEnd::Failure, reader, started), None);
        assert_eq!(cut_off_at(&PumpEnd::Success, reader, started), None);
    }

    #[test]
    fn the_helper_may_take_longer_than_the_reader() {
        assert!(HELPER_EXCHANGE_TIMEOUT.as_secs() >= 60);
    }

    #[test]
    fn helper_cancel_kills_both_arms() {
        // socket arm: shutdown on the held clone ends the peer's read
        let (ours, theirs) = UnixStream::pair().unwrap();
        let cancel = HelperCancel::Socket(Arc::new(ours.try_clone().unwrap()));
        let reader = std::thread::spawn(move || {
            let mut byte = [0u8; 1];
            let mut theirs = theirs;
            std::io::Read::read_exact(&mut theirs, &mut byte)
        });
        let started = std::time::Instant::now();
        cancel.cancel();
        assert!(reader.join().unwrap().is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        // child arm: the kill lands (a sleeper that ignores nothing
        // dies at once, not at its own natural end)
        let child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let cancel = HelperCancel::Child(Arc::new(Mutex::new(Some(child))));
        let started = std::time::Instant::now();
        cancel.cancel();
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // a second cancel on a reaped slot is a no-op
        cancel.cancel();
    }

    #[test]
    fn dropping_a_cancel_handle_leaves_the_helper_running() {
        // the card's copies are dropped on the UI thread, which must not
        // wait for a helper that is waiting for a touch
        let child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let slot = Arc::new(Mutex::new(Some(child)));
        let started = std::time::Instant::now();
        drop(HelperCancel::Child(slot.clone()));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(slot.lock().unwrap().is_some());
        HelperCancel::Child(slot).cancel();
    }

    #[test]
    fn pump_success_flow() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let helper = std::thread::spawn(move || {
            let mut writer = theirs.try_clone().unwrap();
            let mut reader = BufReader::new(theirs);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "martin\n");
            line.clear();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "cookie-1\n");
            writeln!(writer, "PAM_PROMPT_ECHO_OFF Password: ").unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "opensesame\n");
            writeln!(writer, "SUCCESS").unwrap();
        });
        let (notes_tx, notes_rx) = unbounded();
        let mut writer = ours.try_clone().unwrap();
        let (end, _) = pump_conversation(
            BufReader::new(ours),
            &mut writer,
            &["martin", "cookie-1"],
            "opensesame",
            None,
            &notes_tx,
        );
        assert_eq!(end, PumpEnd::Success);
        helper.join().unwrap();
        // nothing but the prompt reached the note channel
        drop(notes_tx);
        assert!(notes_rx.recv_blocking().is_err());
    }

    #[test]
    fn pump_failure_and_notes() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let helper = std::thread::spawn(move || {
            let mut writer = theirs.try_clone().unwrap();
            let mut reader = BufReader::new(theirs);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            reader.read_line(&mut line).unwrap();
            writeln!(writer, "PAM_ERROR_MSG \\101uth failure").unwrap();
            writeln!(writer, "FAILURE").unwrap();
        });
        let (notes_tx, notes_rx) = unbounded();
        let mut writer = ours.try_clone().unwrap();
        let (end, _) = pump_conversation(
            BufReader::new(ours),
            &mut writer,
            &["martin", "cookie-1"],
            "opensesame",
            None,
            &notes_tx,
        );
        assert_eq!(end, PumpEnd::Failure);
        helper.join().unwrap();
        let note = notes_rx.try_recv().unwrap();
        assert!(note.is_error);
        assert_eq!(note.text, "Auth failure");
    }

    #[test]
    fn pump_child_mode_takes_the_cookie_on_stdin() {
        // the setuid helper's shape: the username is argv, the cookie the
        // first stdin line; prompts and answers ride stdout/stdin after
        let script = "read cookie; echo 'PAM_PROMPT_ECHO_OFF Password: '; read pw; echo SUCCESS";
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut writer = child.stdin.take().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let (notes_tx, _notes_rx) = unbounded();
        let (end, _) = pump_conversation(
            reader,
            &mut writer,
            &["cookie-1"],
            "opensesame",
            None,
            &notes_tx,
        );
        drop(writer);
        assert_eq!(end, PumpEnd::Success);
        child.wait().unwrap();
    }

    #[test]
    fn pump_reports_a_broken_helper() {
        // a peer that closes before the handshake: honest failure
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        let (notes_tx, _notes_rx) = unbounded();
        let mut writer = ours.try_clone().unwrap();
        let (end, _) = pump_conversation(
            BufReader::new(ours),
            &mut writer,
            &["martin", "cookie-1"],
            "opensesame",
            None,
            &notes_tx,
        );
        assert!(matches!(end, PumpEnd::Broke(_)));
    }
}
